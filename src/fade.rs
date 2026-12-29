//! Fading from one song into the next: finding where the music really starts
//! and ends, and planning how two songs overlap.

use crate::config::Fade;
use rodio::{ChannelCount, SampleRate, Source};
use std::f32::consts::FRAC_PI_2;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// How much of each end of a song is examined, in seconds.
const LOOK: f32 = 20.0;
/// Loudness is measured in slices this long.
const SLICE: f32 = 0.05;
/// Anything below this counts as silence (dBFS).
const SILENCE: f32 = -50.0;
/// How loud a song is near its start and end.
#[derive(Clone, Debug)]
pub struct Loudness {
    head: Vec<f32>,
    tail: Vec<f32>,
    /// Where `tail` begins, and how long the song is, in seconds.
    tail_from: f32,
    secs: f32,
}

impl Loudness {
    pub fn measure(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let secs = crate::audio::decoder(bytes.clone()).ok()?.total_duration()?.as_secs_f32();
        let tail_from = (secs - LOOK).max(0.0);
        Some(Self { head: levels(bytes.clone(), 0.0)?, tail: levels(bytes, tail_from)?, tail_from, secs })
    }

    /// First and last sound, in seconds: the song without the silence around it.
    fn sound(&self) -> (f32, f32) {
        let first = self.head.iter().position(|l| *l > SILENCE).map(|i| i as f32 * SLICE);
        let last = self.tail.iter().rposition(|l| *l > SILENCE).map(|i| (self.tail_from + (i + 1) as f32 * SLICE).min(self.secs));
        let start = first.unwrap_or(0.0);
        (start, last.unwrap_or(self.secs).max(start))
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
    /// Start the next song when this one gets here...
    pub at: f32,
    /// ...from this point in the next song,
    pub next_from: f32,
    /// with both playing for this long.
    pub len: f32,
    /// Shape of each fade: 1 keeps the loudness level when both use it, less
    /// holds on to full volume for longer, more stays quiet for longer.
    pub shape_out: f32,
    pub shape_in: f32,
}

impl Mix {
    /// `secs` is how long the songs overlap.
    pub fn plan(fade: Fade, secs: f32, now: &Loudness, next: &Loudness) -> Option<Self> {
        let (shape_out, shape_in) = match fade {
            Fade::Off => return None,
            // The song finishes by itself and stays clearly audible, while the
            // next one comes up underneath.
            Fade::Auto => (0.5, 2.0),
            Fade::Fixed => (2.0, 2.0),
        };
        let ((start, end), (next_start, next_end)) = (now.sound(), next.sound());
        // Never let a fade eat most of a short song.
        let len = secs.min((end - start).min(next_end - next_start) / 3.0).max(0.05);
        Some(Self { at: end - len, next_from: next_start, len, shape_out, shape_in })
    }
}

/// A fade-out that can be scheduled while the song is already playing.
/// Counted in output frames since the source started.
pub struct FadeOut {
    from: AtomicU64,
    len: AtomicU64,
    shape: AtomicU32,
}

impl FadeOut {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { from: AtomicU64::new(u64::MAX), len: AtomicU64::new(1), shape: AtomicU32::new(0) })
    }
    pub fn schedule(&self, from: u64, len: u64, shape: f32) {
        self.shape.store(shape.to_bits(), Relaxed);
        self.len.store(len.max(1), Relaxed);
        self.from.store(from, Relaxed);
    }
}

/// Applies the fades, sample by sample.
pub struct Faded<S> {
    source: S,
    fade_in: u64,
    shape: f32,
    fade_out: Arc<FadeOut>,
    frame: u64,
    channel: u16,
    gain: f32,
}

impl<S: Source> Faded<S> {
    pub fn new(source: S, fade_in: u64, shape: f32, fade_out: Arc<FadeOut>) -> Self {
        Self { source, fade_in, shape, fade_out, frame: 0, channel: 0, gain: 1.0 }
    }
}

impl<S: Source> Iterator for Faded<S> {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.channel == 0 {
            self.gain = 1.0;
            if self.frame < self.fade_in {
                self.gain = (self.frame as f32 / self.fade_in as f32 * FRAC_PI_2).sin().powf(self.shape);
            }
            let from = self.fade_out.from.load(Relaxed);
            if self.frame >= from {
                let done = (self.frame - from) as f32 / self.fade_out.len.load(Relaxed) as f32;
                if done >= 1.0 {
                    return None;
                }
                self.gain *= (done * FRAC_PI_2).cos().max(0.0).powf(f32::from_bits(self.fade_out.shape.load(Relaxed)));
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
    fn finds_the_silence_around_a_song() {
        let (start, end) = soft().sound();
        assert!(close(start, 2.0) && close(end, 99.0), "{start} {end}");
        // All silence must not produce nonsense.
        assert_eq!(song(&[(400, -100.0)], &[(400, -100.0)]).sound(), (0.0, 100.0));
    }

    #[test]
    fn plans() {
        let abrupt = song(&[(400, -10.0)], &[(400, -10.0)]);
        // The next song joins 5 s before this one goes quiet, silence skipped.
        let m = Mix::plan(Fade::Auto, 5.0, &soft(), &soft()).unwrap();
        assert!(close(m.at, 94.0) && close(m.len, 5.0) && close(m.next_from, 2.0), "{m:?}");
        let m = Mix::plan(Fade::Fixed, 6.0, &soft(), &abrupt).unwrap();
        assert!(close(m.at, 93.0) && close(m.len, 6.0) && m.next_from == 0.0, "{m:?}");
        assert!(Mix::plan(Fade::Off, 5.0, &soft(), &soft()).is_none());
    }

    #[test]
    fn fades_are_smooth() {
        let ones = || rodio::buffer::SamplesBuffer::new(ChannelCount::new(1).unwrap(), SampleRate::new(1000).unwrap(), vec![1.0f32; 6000]);
        for fade in [Fade::Auto, Fade::Fixed] {
            let mix = Mix::plan(fade, 5.0, &soft(), &soft()).unwrap();
            let out = FadeOut::new();
            out.schedule(1000, 5000, mix.shape_out);
            let old: Vec<f32> = Faded::new(ones(), 0, 1.0, out).collect();
            let new: Vec<f32> = Faded::new(ones(), 5000, mix.shape_in, FadeOut::new()).collect();
            assert_eq!((old.len(), new.len(), old[999]), (6000, 6000, 1.0));
            // Always in one direction, without jumps, and hardly louder than one song.
            assert!(old.windows(2).all(|w| w[1] <= w[0] && w[0] - w[1] < 0.02));
            assert!(new.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] < 0.02));
            assert!((0..5000).all(|i| old[1000 + i].powi(2) + new[i].powi(2) < 1.15));
            if fade == Fade::Auto {
                // Over 80% two seconds in, over half four seconds in.
                assert!(old[3000] > 0.8 && old[5000] > 0.5 && new[1000] < 0.12, "{} {} {}", old[3000], old[5000], new[1000]);
            }
        }
    }

    #[test]
    fn measures_real_songs() {
        let Some(root) = std::env::var_os("SABERTUNES_TEST_DIR") else { return };
        for song in crate::library::scan(Path::new(&root), None, |_| {}) {
            let t = std::time::Instant::now();
            let l = Loudness::measure(&song.audio).unwrap();
            let (start, end) = l.sound();
            println!("{:32} sounds from {start:.1} to {end:.1} of {:.1} s, {}ms", song.title, song.secs, t.elapsed().as_millis());
            assert!(start < end);
        }
    }
}
