//! Audio output: opens the default device, decodes a song and resamples it to
//! the device rate with a windowed-sinc filter (most maps are 44.1 kHz while
//! Windows usually mixes at 48 kHz, and rodio's own converter is only linear).

use crate::fade::{FadeOut, Faded, Mix, Song};
use rodio::source::SeekError;
use rodio::{ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, SampleRate, Source};
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub struct Output {
    sink: MixerDeviceSink,
    player: Player,
    /// Set from the audio thread when the device vanished or the default changed.
    lost: Arc<AtomicBool>,
    /// Where in the song the current source started.
    base: Duration,
    fade_out: Arc<FadeOut>,
    /// The previous song while it fades out.
    outgoing: Option<Player>,
}

pub enum LoadError {
    /// The song itself can't be read or decoded.
    Song(String),
    /// The device is unusable.
    Device(String),
}

impl Output {
    pub fn open() -> Result<Self, String> {
        let lost = Arc::new(AtomicBool::new(false));
        let flag = lost.clone();
        let mut sink = DeviceSinkBuilder::from_default_device()
            .map_err(|e| e.to_string())?
            .with_error_callback(move |e| {
                use rodio::cpal::ErrorKind::*;
                // Reopen for these. Other errors are often passing hiccups; the
                // player notices by itself if the sound really stops.
                if matches!(e.kind(), DeviceNotAvailable | StreamInvalidated | HostUnavailable) {
                    flag.store(true, Ordering::Relaxed);
                }
            })
            .open_stream()
            .map_err(|e| e.to_string())?;
        sink.log_on_drop(false);
        let player = Player::connect_new(sink.mixer());
        Ok(Self { sink, player, lost, base: Duration::ZERO, fade_out: FadeOut::new(), outgoing: None })
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Replace whatever is playing. Returns the song length when known.
    pub fn load(&mut self, path: &Path, start: Duration, volume: f32, play: bool) -> Result<Option<Duration>, LoadError> {
        if self.is_lost() {
            return Err(LoadError::Device("Audio device was disconnected".into()));
        }
        let (player, fade_out, length) = self.prepare(path, start, 0.0, 1.0, volume)?;
        if !play {
            player.pause();
        }
        self.player.set_volume(0.0);
        self.player = player;
        self.fade_out = fade_out;
        self.outgoing = None;
        self.base = start;
        Ok(length)
    }

    /// Start the next song while the current one fades out underneath.
    pub fn mix_into(&mut self, path: &Path, mix: &Mix, volume: f32) -> Result<Option<Duration>, LoadError> {
        let start = Duration::from_secs_f32(mix.next_from);
        let (player, fade_out, length) = self.prepare(path, start, mix.len, mix.shape_in, volume)?;
        let rate = self.sink.config().sample_rate().get() as f32;
        let base = self.base.as_secs_f32();
        // A fade can't begin in the past, e.g. after seeking close to the end.
        let from = (mix.at - base).max(self.player.get_pos().as_secs_f32() + 0.01);
        let len = (mix.at + mix.len - base - from).max(0.05);
        self.fade_out.schedule((from * rate) as u64, (len * rate) as u64, mix.shape_out);
        self.outgoing = Some(std::mem::replace(&mut self.player, player));
        self.fade_out = fade_out;
        self.base = start;
        Ok(length)
    }

    /// A fresh Player per song, so there's no waiting for the old one to drain.
    fn prepare(&self, path: &Path, start: Duration, fade_in: f32, shape: f32, volume: f32) -> Result<(Player, Arc<FadeOut>, Option<Duration>), LoadError> {
        // Read it all up front: no disk stalls while playing, and the game's
        // files are never held open.
        let bytes = std::fs::read(path).map_err(|e| LoadError::Song(e.to_string()))?;
        let rate = self.sink.config().sample_rate();
        let (source, length) = open_source(bytes, start, rate).map_err(LoadError::Song)?;
        let fade_out = FadeOut::new();
        let player = Player::connect_new(self.sink.mixer());
        player.set_volume(volume);
        player.append(Faded::new(source, (fade_in * rate.get() as f32) as u64, shape, fade_out.clone()));
        Ok((player, fade_out, length))
    }

    /// Everything that can be heard right now.
    fn players(&self) -> impl Iterator<Item = &Player> {
        std::iter::once(&self.player).chain(&self.outgoing)
    }

    pub fn position(&self) -> Duration {
        self.base + self.player.get_pos()
    }
    pub fn finished(&self) -> bool {
        self.player.empty()
    }
    pub fn set_volume(&self, v: f32) {
        self.players().for_each(|p| p.set_volume(v));
    }
    pub fn play(&self) {
        self.players().for_each(Player::play);
    }
    /// Pause with a very short fade so it doesn't click.
    pub fn pause(&self, volume: f32) {
        if self.player.is_paused() {
            return;
        }
        for i in (0..6).rev() {
            self.set_volume(volume * i as f32 / 6.0);
            std::thread::sleep(Duration::from_millis(6));
        }
        self.players().for_each(Player::pause);
        std::thread::sleep(Duration::from_millis(10));
        self.set_volume(volume);
    }
}

type Boxed = Box<dyn Source + Send>;

pub fn decoder(bytes: Vec<u8>) -> Result<Song, String> {
    let len = bytes.len() as u64;
    Decoder::builder()
        .with_data(Cursor::new(bytes))
        .with_byte_len(len)
        .with_seekable(true)
        .with_gapless(true)
        .build()
        .map_err(|e| e.to_string())
}

fn open_source(bytes: Vec<u8>, start: Duration, rate: SampleRate) -> Result<(Boxed, Option<Duration>), String> {
    let mut dec = decoder(bytes)?;
    let length = dec.total_duration();
    if !start.is_zero() {
        dec.try_seek(start).map_err(|e| e.to_string())?;
    }
    let src: Boxed = if dec.sample_rate() == rate {
        Box::new(dec)
    } else {
        Box::new(Resampler::new(dec, rate))
    };
    Ok((src, length))
}

const TAPS: usize = 48;
const BLOCK: usize = 1024;

struct Resampler<S> {
    src: S,
    channels: usize,
    to: SampleRate,
    /// Input step per output frame, as a fraction step / phases.
    step: usize,
    phases: usize,
    /// `phases` filters of `TAPS` coefficients.
    table: Vec<f32>,
    /// Planar input history.
    buf: Vec<Vec<f32>>,
    pos: usize,
    phase: usize,
    /// Input frames left to output after the source ended.
    tail: Option<usize>,
    ch: usize,
}

impl<S: Source> Resampler<S> {
    fn new(src: S, to: SampleRate) -> Self {
        let (from, out) = (src.sample_rate().get() as usize, to.get() as usize);
        let g = gcd(from, out);
        let (mut step, mut phases) = (from / g, out / g);
        if phases > 2048 {
            // Odd rates (44099 Hz exists!): the nearest ratio is inaudibly off.
            step = (from as f64 / out as f64 * 2048.0).round() as usize;
            phases = 2048;
        }
        let cutoff = (out as f64 / from as f64).min(1.0) * 0.94;
        let half = TAPS as f64 / 2.0;
        let mut table = Vec::with_capacity(phases * TAPS);
        for p in 0..phases {
            let frac = p as f64 / phases as f64;
            let row: Vec<f64> = (0..TAPS)
                .map(|t| {
                    let x = t as f64 - (half - 1.0) - frac;
                    let w = 1.0 - (x / half).powi(2);
                    let window = if w > 0.0 { bessel(8.0 * w.sqrt()) } else { 0.0 };
                    sinc(x * cutoff) * window
                })
                .collect();
            let sum: f64 = row.iter().sum();
            table.extend(row.iter().map(|v| (v / sum) as f32));
        }
        let channels = src.channels().get() as usize;
        Self {
            src, channels, to, step, phases, table,
            // Leading zeros so the first output lines up with the first input.
            buf: vec![vec![0.0; TAPS / 2 - 1]; channels],
            pos: 0, phase: 0, tail: None, ch: 0,
        }
    }

    /// Make sure a full filter window is available at `pos`.
    fn fill(&mut self) -> bool {
        while self.buf[0].len() < self.pos + TAPS {
            if let Some(end) = self.tail {
                return self.pos < end;
            }
            for b in &mut self.buf {
                b.drain(..self.pos);
            }
            self.pos = 0;
            for _ in 0..BLOCK {
                match self.src.next() {
                    Some(first) => {
                        self.buf[0].push(first);
                        for c in 1..self.channels {
                            let v = self.src.next().unwrap_or(0.0);
                            self.buf[c].push(v);
                        }
                    }
                    None => {
                        self.tail = Some(self.buf[0].len().saturating_sub(TAPS / 2 - 1));
                        for b in &mut self.buf {
                            b.extend([0.0; TAPS]);
                        }
                        break;
                    }
                }
            }
        }
        self.tail.is_none_or(|end| self.pos < end)
    }
}

impl<S: Source> Iterator for Resampler<S> {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.ch == 0 && !self.fill() {
            return None;
        }
        let input = &self.buf[self.ch][self.pos..self.pos + TAPS];
        let filter = &self.table[self.phase * TAPS..(self.phase + 1) * TAPS];
        // Eight running sums so the compiler can vectorise it.
        let mut acc = [0.0f32; 8];
        for (x, f) in input.chunks_exact(8).zip(filter.chunks_exact(8)) {
            for i in 0..8 {
                acc[i] += x[i] * f[i];
            }
        }
        self.ch += 1;
        if self.ch == self.channels {
            self.ch = 0;
            self.phase += self.step;
            self.pos += self.phase / self.phases;
            self.phase %= self.phases;
        }
        Some(acc.iter().sum())
    }
}

impl<S: Source> Source for Resampler<S> {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.src.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.to
    }
    fn total_duration(&self) -> Option<Duration> {
        self.src.total_duration()
    }
    fn try_seek(&mut self, _: Duration) -> Result<(), SeekError> {
        // Seeking reopens the song at the new position instead.
        Err(SeekError::NotSupported { underlying_source: "Resampler" })
    }
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}
fn sinc(x: f64) -> f64 {
    let p = std::f64::consts::PI * x;
    if p.abs() < 1e-9 { 1.0 } else { p.sin() / p }
}
/// Modified Bessel function I0, for the Kaiser window.
fn bessel(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..40 {
        term *= (x / (2.0 * k as f64)).powi(2);
        sum += term;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampled_sine_is_clean_and_right_length() {
        for (from, to) in [(44100u32, 48000u32), (48000, 44100), (96000, 48000), (44099, 48000), (32000, 48000)] {
            let freq = 5000.0f32;
            let n = from as usize;
            let data: Vec<f32> = (0..n)
                .map(|i| (i as f64 * freq as f64 * std::f64::consts::TAU / from as f64).sin() as f32)
                .collect();
            let src = rodio::buffer::SamplesBuffer::new(ChannelCount::new(1).unwrap(), SampleRate::new(from).unwrap(), data);
            let out: Vec<f32> = Resampler::new(src, SampleRate::new(to).unwrap()).collect();
            assert!((out.len() as i64 - to as i64).abs() <= if from == 44099 { 15 } else { 2 }, "{from}->{to}: {}", out.len());
            let worst = out[200..out.len() - 200].iter().enumerate().map(|(i, v)| {
                let want = ((i + 200) as f64 * freq as f64 * std::f64::consts::TAU / to as f64).sin() as f32;
                (v - want).abs()
            }).fold(0.0, f32::max);
            println!("{from}->{to} worst error {worst}");
            assert!(worst < if from == 44099 { 2.1 } else { 0.002 }, "{from}->{to}: {worst}");
        }
    }

    /// Decode real maps: SABERTUNES_TEST_DIR=<CustomLevels> cargo test
    #[test]
    fn decodes_and_seeks_real_songs() {
        let Some(root) = std::env::var_os("SABERTUNES_TEST_DIR") else { return };
        let rate = SampleRate::new(48000).unwrap();
        for song in crate::library::scan(Path::new(&root), None, |_| {}) {
            let bytes = std::fs::read(&song.audio).unwrap();
            let (src, len) = open_source(bytes.clone(), Duration::ZERO, rate).map_err(|e| format!("{}: {e}", song.title)).unwrap();
            let ch = src.channels().get() as f64;
            let secs = src.count() as f64 / ch / 48000.0;
            assert!((secs - song.secs as f64).abs() < 3.0, "{}: {secs} vs {}", song.title, song.secs);
            let at = Duration::from_secs_f64(secs * 0.75);
            let t = std::time::Instant::now();
            let (src, _) = open_source(bytes, at, rate).unwrap();
            let seek_ms = t.elapsed().as_millis();
            let left = src.count() as f64 / ch / 48000.0;
            println!("{:30} {secs:7.2}s decoder={len:?} left after 75% seek {left:.2}s, seek {seek_ms}ms", song.title);
            assert!((left - secs * 0.25).abs() < 0.1, "{}: seek landed wrong", song.title);
        }
    }
}
