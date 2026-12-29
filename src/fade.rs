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
/// This far below the song's usual level counts as quiet (dB).
const QUIET: f32 = 18.0;
/// Longest quiet stretch that is overlapped at either end.
const LONGEST: f32 = 8.0;

/// Landmarks of a song, in seconds from its start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edges {
    /// First sound.
    pub start: f32,
    /// First properly loud moment.
    pub full: f32,
    /// End of the last properly loud moment.
    pub quiet: f32,
    /// Last sound.
    pub end: f32,
}

impl Edges {
    pub fn measure(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let secs = crate::audio::decoder(bytes.clone()).ok()?.total_duration()?.as_secs_f32();
        let head = levels(bytes.clone(), 0.0)?;
        let from = (secs - LOOK).max(0.0);
        let tail = levels(bytes, from)?;
        Some(Self::find(&head, &tail, from, secs))
    }

    fn find(head: &[f32], tail: &[f32], tail_from: f32, secs: f32) -> Self {
        let mut all: Vec<f32> = head.iter().chain(tail).copied().collect();
        all.sort_by(f32::total_cmp);
        let usual = all.get(all.len() * 9 / 10).copied().unwrap_or(-100.0);
        let loud = (usual - QUIET).max(SILENCE + 5.0);
        let first = |over: f32| head.iter().position(|l| *l > over).map(|i| i as f32 * SLICE);
        let last = |over: f32| tail.iter().rposition(|l| *l > over).map(|i| (tail_from + (i + 1) as f32 * SLICE).min(secs));
        let start = first(SILENCE).unwrap_or(0.0);
        let end = last(SILENCE).unwrap_or(secs).max(start);
        Self {
            start,
            // No loud part within reach: it's quiet for at least that long.
            full: first(loud).unwrap_or(LOOK.min(secs)).max(start),
            quiet: last(loud).unwrap_or(tail_from).clamp(start, end),
            end,
        }
    }

    fn length(&self) -> f32 {
        self.end - self.start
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
    /// Start the next song when the current one gets here...
    pub at: f32,
    /// ...from this point in the next song,
    pub next_from: f32,
    pub fade_in: f32,
    /// and fade the current one out over this stretch.
    pub fade_out_from: f32,
    pub fade_out: f32,
}

impl Mix {
    pub fn plan(fade: Fade, secs: f32, now: &Edges, next: &Edges) -> Option<Self> {
        // Never let a fade eat most of a short song.
        let most = now.length().min(next.length()) / 3.0;
        match fade {
            Fade::Off => None,
            Fade::Fixed => {
                let len = secs.min(most).max(0.05);
                let at = now.end - len;
                Some(Self { at, next_from: next.start, fade_in: len, fade_out_from: at, fade_out: len })
            }
            Fade::Auto => {
                // Lay the quiet intro over the last loud moments, so the next song
                // gets going just as this one dies away. Without quiet parts this
                // comes down to a quick, gapless change.
                let intro = (next.full - next.start).min(LONGEST).min(most);
                let outro = (now.end - now.quiet).clamp(0.4, LONGEST).min(most.max(0.05));
                let from = now.end - outro;
                Some(Self { at: from - intro, next_from: next.start, fade_in: intro.clamp(0.02, 1.0), fade_out_from: from, fade_out: outro })
            }
        }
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

    #[test]
    fn finds_silence_and_quiet_parts() {
        // 2 s silence, 3 s quiet, then loud; loud until 5 s before the end, quiet for 4 s, silence for 1 s.
        let part = |spec: &[(usize, f32)]| spec.iter().flat_map(|&(n, l)| vec![l; n]).collect::<Vec<_>>();
        let head = part(&[(40, -100.0), (60, -40.0), (300, -10.0)]);
        let tail = part(&[(300, -10.0), (80, -40.0), (20, -100.0)]);
        let e = Edges::find(&head, &tail, 80.0, 100.0);
        assert!(close(e.start, 2.0) && close(e.full, 5.0) && close(e.quiet, 95.0) && close(e.end, 99.0), "{e:?}");
        // All silence must not produce nonsense.
        let e = Edges::find(&[-100.0; 400], &[-100.0; 400], 80.0, 100.0);
        assert!(e.start == 0.0 && e.end == 100.0 && e.quiet >= e.start && e.full <= e.end, "{e:?}");
    }

    #[test]
    fn plans() {
        let a = Edges { start: 2.0, full: 5.0, quiet: 95.0, end: 99.0 };
        let abrupt = Edges { start: 0.5, full: 0.5, quiet: 60.0, end: 60.0 };
        // The next song gets loud (3 s in) exactly where this one goes quiet.
        let m = Mix::plan(Fade::Auto, 5.0, &a, &a).unwrap();
        assert!(close(m.at + 3.0, 95.0) && m.next_from == 2.0 && close(m.fade_out_from + m.fade_out, 99.0), "{m:?}");
        let m = Mix::plan(Fade::Auto, 5.0, &abrupt, &abrupt).unwrap();
        assert!(close(m.at, 59.6) && m.next_from == 0.5, "{m:?}");
        let m = Mix::plan(Fade::Fixed, 5.0, &a, &abrupt).unwrap();
        assert!(close(m.at, 94.0) && m.fade_in == 5.0 && m.fade_out == 5.0, "{m:?}");
        let tiny = Edges { start: 0.0, full: 0.0, quiet: 3.0, end: 3.0 };
        assert!(close(Mix::plan(Fade::Fixed, 12.0, &tiny, &a).unwrap().fade_out, 1.0));
        assert!(Mix::plan(Fade::Off, 5.0, &a, &a).is_none());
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
            let e = Edges::measure(&song.audio).unwrap();
            println!("{:32} of {:6.1}s {e:.1?} in {}ms", song.title, song.secs, t.elapsed().as_millis());
            assert!(e.start <= e.full && e.quiet <= e.end && e.start < e.end);
        }
    }
}
