//! Fading from one song into the next: finding where the music really starts
//! and ends, and planning how two songs overlap.

use crate::config::Fade;
use rodio::{ChannelCount, SampleRate, Source};
use std::f32::consts::FRAC_PI_2;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// How much of each end of a song is examined, in seconds.
const LOOK: f32 = 20.0;
/// Loudness is measured in slices this long.
const SLICE: f32 = 0.05;
/// Anything below this counts as silence (dBFS).
const SILENCE: f32 = -55.0;
/// What an automatic fade does at a given strength, from 0 (gentle) to 1 (strong).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// Shortest and longest overlap, in seconds.
    pub shortest: f32,
    pub longest: f32,
    /// How far below the song's usual level counts as quiet (dB). Gentle fades
    /// wait until the music has nearly died away.
    quiet: f32,
}

impl Style {
    pub fn of(strength: f32) -> Self {
        let between = |gentle: f32, strong: f32| gentle + (strong - gentle) * strength.clamp(0.0, 1.0);
        Self { shortest: between(2.0, 5.0), longest: between(4.0, 12.0), quiet: between(36.0, 14.0) }
    }
}

/// How loud a song is near its start and end.
#[derive(Clone, Debug)]
pub struct Loudness {
    head: Vec<f32>,
    tail: Vec<f32>,
    /// Where `tail` begins, and how long the song is, in seconds.
    tail_from: f32,
    secs: f32,
}

/// Landmarks of a song, in seconds from its start.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Edges {
    /// First sound.
    start: f32,
    /// First properly loud moment.
    full: f32,
    /// End of the last properly loud moment.
    quiet: f32,
    /// Last sound.
    end: f32,
}

impl Loudness {
    pub fn measure(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let secs = crate::audio::decoder(bytes.clone()).ok()?.total_duration()?.as_secs_f32();
        let tail_from = (secs - LOOK).max(0.0);
        Some(Self { head: levels(bytes.clone(), 0.0)?, tail: levels(bytes, tail_from)?, tail_from, secs })
    }

    fn edges(&self, quiet: f32) -> Edges {
        let mut all: Vec<f32> = self.head.iter().chain(&self.tail).copied().collect();
        all.sort_by(f32::total_cmp);
        let usual = all.get(all.len() * 9 / 10).copied().unwrap_or(-100.0);
        let loud = (usual - quiet).max(SILENCE + 5.0);
        let first = |over: f32| self.head.iter().position(|l| *l > over).map(|i| i as f32 * SLICE);
        let last = |over: f32| self.tail.iter().rposition(|l| *l > over).map(|i| (self.tail_from + (i + 1) as f32 * SLICE).min(self.secs));
        let start = first(SILENCE).unwrap_or(0.0);
        let end = last(SILENCE).unwrap_or(self.secs).max(start);
        Edges {
            start,
            // No loud part within reach: it's quiet for at least that long.
            full: first(loud).unwrap_or(LOOK.min(self.secs)).max(start),
            quiet: last(loud).unwrap_or(self.tail_from).clamp(start, end),
            end,
        }
    }
}

/// Loudness of each slice of up to `LOOK` seconds, in dBFS.
fn levels(bytes: Vec<u8>, from: f32) -> Option<Vec<f32>> {
    let mut song = crate::audio::decoder(bytes).ok()?;
    if from > 0.0 {
        song.try_seek(Duration::from_secs_f32(from)).ok()?;
    }
    let per_slice = ((song.sample_rate().get() as f32 * SLICE) as usize * song.channels().get() as usize).max(1);
    let samples: Vec<f32> = song.take(per_slice * (LOOK / SLICE) as usize).collect();
    let level = |s: &[f32]| 10.0 * (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).max(1e-10).log10();
    Some(samples.chunks(per_slice).map(level).collect())
}

/// How to get from one song to the next. Positions are in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mix {
    /// Start the next song, and start lowering this one, here...
    pub at: f32,
    /// ...from this point in the next song,
    pub next_from: f32,
    /// with one going down and the other coming up over this long.
    pub len: f32,
}

impl Mix {
    /// `secs` is the length of a fixed fade, `strength` that of an automatic one.
    pub fn plan(fade: Fade, secs: f32, strength: f32, now: &Loudness, next: &Loudness) -> Option<Self> {
        let style = Style::of(strength);
        let (now, next) = (now.edges(style.quiet), next.edges(style.quiet));
        let len = match fade {
            Fade::Off => return None,
            Fade::Fixed => secs,
            // As long as the quiet parts last. Songs without any still get a
            // proper fade rather than a cut.
            Fade::Auto => (now.end - now.quiet + next.full - next.start).clamp(style.shortest, style.longest),
        };
        // Never let a fade eat most of a short song.
        let most = (now.end - now.start).min(next.end - next.start) / 3.0;
        let len = len.min(most).max(0.05);
        Some(Self { at: now.end - len, next_from: next.start, len })
    }
}

/// A fade-out that can be scheduled while the song is already playing.
/// Counted in output frames since the source started.
pub struct FadeOut {
    from: AtomicU64,
    len: AtomicU64,
}

impl FadeOut {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { from: AtomicU64::new(u64::MAX), len: AtomicU64::new(1) })
    }
    pub fn schedule(&self, from: u64, len: u64) {
        self.len.store(len.max(1), Relaxed);
        self.from.store(from, Relaxed);
    }
}

/// Applies the fades, sample by sample. Equal-power curves keep the loudness
/// steady while two songs overlap.
pub struct Faded<S> {
    source: S,
    fade_in: u64,
    fade_out: Arc<FadeOut>,
    frame: u64,
    channel: u16,
    gain: f32,
}

impl<S: Source> Faded<S> {
    pub fn new(source: S, fade_in: u64, fade_out: Arc<FadeOut>) -> Self {
        Self { source, fade_in, fade_out, frame: 0, channel: 0, gain: 1.0 }
    }
}

impl<S: Source> Iterator for Faded<S> {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.channel == 0 {
            self.gain = 1.0;
            if self.frame < self.fade_in {
                self.gain = (self.frame as f32 / self.fade_in as f32 * FRAC_PI_2).sin();
            }
            let from = self.fade_out.from.load(Relaxed);
            if self.frame >= from {
                let done = (self.frame - from) as f32 / self.fade_out.len.load(Relaxed) as f32;
                if done >= 1.0 {
                    return None;
                }
                self.gain *= (done * FRAC_PI_2).cos();
            }
            self.frame += 1;
        }
        self.channel = (self.channel + 1) % self.source.channels().get();
        self.source.next().map(|v| v * self.gain)
    }
}

impl<S: Source> Source for Faded<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.source.current_span_len()
    }
    fn channels(&self) -> ChannelCount {
        self.source.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.source.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.source.total_duration()
    }
}

pub type Song = rodio::Decoder<Cursor<Vec<u8>>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.06
    }

    fn song(head: &[(usize, f32)], tail: &[(usize, f32)]) -> Loudness {
        let part = |spec: &[(usize, f32)]| spec.iter().flat_map(|&(n, l)| vec![l; n]).collect();
        Loudness { head: part(head), tail: part(tail), tail_from: 80.0, secs: 100.0 }
    }

    /// 2 s silence, 3 s quiet, loud until 95 s, quiet until 99 s, silence.
    fn soft() -> Loudness {
        song(&[(40, -100.0), (60, -35.0), (300, -10.0)], &[(300, -10.0), (80, -35.0), (20, -100.0)])
    }

    #[test]
    fn finds_silence_and_quiet_parts() {
        let e = soft().edges(18.0);
        assert!(close(e.start, 2.0) && close(e.full, 5.0) && close(e.quiet, 95.0) && close(e.end, 99.0), "{e:?}");
        // All silence must not produce nonsense.
        let e = song(&[(400, -100.0)], &[(400, -100.0)]).edges(18.0);
        assert!(e.start == 0.0 && e.end == 100.0 && e.quiet >= e.start && e.full <= e.end, "{e:?}");
    }

    #[test]
    fn plans() {
        let abrupt = song(&[(400, -10.0)], &[(400, -10.0)]);
        let auto = |strength, now: &Loudness, next: &Loudness| Mix::plan(Fade::Auto, 5.0, strength, now, next).unwrap();
        // Quiet parts of 4 s and 3 s, but a gentle fade doesn't count them yet.
        assert!(close(auto(0.0, &soft(), &soft()).len, 2.0));
        let m = auto(1.0, &soft(), &soft());
        assert!(close(m.len, 7.0) && close(m.at, 92.0) && close(m.next_from, 2.0), "{m:?}");
        // Never a cut, and stronger is never shorter.
        let lens: Vec<f32> = (0..=10).map(|i| auto(i as f32 / 10.0, &abrupt, &abrupt).len).collect();
        assert!(lens[0] >= 2.0 && lens.windows(2).all(|w| w[0] <= w[1]), "{lens:?}");
        let m = Mix::plan(Fade::Fixed, 6.0, 0.0, &soft(), &abrupt).unwrap();
        assert!(close(m.at, 93.0) && close(m.len, 6.0) && m.next_from == 0.0, "{m:?}");
        assert!(Mix::plan(Fade::Off, 5.0, 0.5, &soft(), &soft()).is_none());
    }

    #[test]
    fn fades_keep_the_power_steady() {
        let ones = || rodio::buffer::SamplesBuffer::new(ChannelCount::new(1).unwrap(), SampleRate::new(1000).unwrap(), vec![1.0f32; 1000]);
        let out = FadeOut::new();
        out.schedule(200, 500);
        let old: Vec<f32> = Faded::new(ones(), 0, out).collect();
        let new: Vec<f32> = Faded::new(ones(), 500, FadeOut::new()).collect();
        assert_eq!((old.len(), new.len()), (700, 1000));
        assert_eq!(old[199], 1.0);
        for i in 0..500 {
            let power = old[200 + i].powi(2) + new[i].powi(2);
            assert!((power - 1.0).abs() < 0.001, "{i}: {power}");
        }
    }

    #[test]
    fn measures_real_songs() {
        let Some(root) = std::env::var_os("SABERTUNES_TEST_DIR") else { return };
        for song in crate::library::scan(Path::new(&root), None, |_| {}) {
            let t = std::time::Instant::now();
            let l = Loudness::measure(&song.audio).unwrap();
            let lens = [0.0, 0.3, 0.6, 1.0].map(|v| Mix::plan(Fade::Auto, 5.0, v, &l, &l).unwrap().len);
            println!("{:32} {:.1?} fades {lens:.1?} in {}ms", song.title, l.edges(Style::of(0.3).quiet), t.elapsed().as_millis());
            assert!(lens.windows(2).all(|w| w[0] <= w[1]));
        }
    }
}
