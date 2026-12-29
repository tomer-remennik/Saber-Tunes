//! The playback thread. It owns the audio device, the queue and the media
//! controls, so music keeps going whatever the window is doing.

use crate::audio::{LoadError, Output};
use crate::config::{Fade, Repeat};
use crate::fade::{Loudness, Mix};
use crate::library::Song;
use crate::media::Media;
use crate::queue::Queue;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg_attr(not(windows), allow(dead_code))]
pub enum Cmd {
    Order(Vec<Arc<Song>>),
    /// Show a song without playing it (restoring the last session).
    Cue(Arc<Song>, f32),
    PlaySong(Arc<Song>),
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    SeekTo(f32),
    SeekBy(f32),
    Volume(f32),
    Shuffle(bool),
    Repeat(Repeat),
    /// Kind of fade, length of a fixed one, overlap of an automatic one.
    Fade(Fade, f32, f32),
    /// How loud the ends of a song are, measured in the background.
    Measured(PathBuf, Option<Loudness>),
    Quit,
}

/// What the window shows.
#[derive(Clone)]
pub struct State {
    pub song: Option<Arc<Song>>,
    pub playing: bool,
    pub secs: f32,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub error: Option<String>,
    position: f32,
    at: Instant,
}

impl State {
    pub fn position(&self) -> f32 {
        let p = if self.playing { self.position + self.at.elapsed().as_secs_f32() } else { self.position };
        if self.secs > 0.0 { p.min(self.secs) } else { p }
    }
}

#[derive(Clone)]
pub struct Handle {
    tx: Sender<Cmd>,
    state: Arc<Mutex<State>>,
}

impl Handle {
    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }
    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }
}

pub fn commands() -> (Sender<Cmd>, Receiver<Cmd>) {
    channel()
}

pub fn spawn(
    (tx, rx): (Sender<Cmd>, Receiver<Cmd>),
    media: Option<Media>,
    volume: f32,
    shuffle: bool,
    repeat: Repeat,
    fade: (Fade, f32, f32),
    wake: impl Fn() + Send + 'static,
) -> (Handle, std::thread::JoinHandle<()>) {
    let state = Arc::new(Mutex::new(State {
        song: None, playing: false, secs: 0.0, shuffle, repeat, error: None, position: 0.0, at: Instant::now(),
    }));
    let measure = measurer(tx.clone());
    let handle = Handle { tx, state: state.clone() };
    let core = Core {
        rx, state, media, wake: Box::new(wake),
        queue: Queue::new(shuffle, repeat),
        volume, out: None, song: None, secs: 0.0, position: Duration::ZERO, playing: false, loaded: false,
        paused_at: Instant::now(),
        fade, measure, measured: HashMap::new(), mix_at: None, last_moved: (Duration::ZERO, Instant::now()),
    };
    let thread = std::thread::Builder::new().name("player".into()).spawn(move || core.run()).expect("player thread");
    (handle, thread)
}

/// Measures songs one at a time, off the playback thread.
fn measurer(tx: Sender<Cmd>) -> Sender<PathBuf> {
    let (ask, asked) = channel::<PathBuf>();
    std::thread::spawn(move || {
        while let Ok(path) = asked.recv() {
            let loudness = Loudness::measure(&path);
            if tx.send(Cmd::Measured(path, loudness)).is_err() {
                return;
            }
        }
    });
    ask
}

/// Reopen the sound device when playback stands still this long.
const STUCK_AFTER: Duration = Duration::from_millis(1500);

/// Release the sound device after being paused this long, so the PC can sleep.
const RELEASE_AFTER: Duration = Duration::from_secs(15);

struct Core {
    rx: Receiver<Cmd>,
    state: Arc<Mutex<State>>,
    media: Option<Media>,
    wake: Box<dyn Fn() + Send>,
    queue: Queue,
    volume: f32,
    out: Option<Output>,
    song: Option<Arc<Song>>,
    secs: f32,
    position: Duration,
    playing: bool,
    /// Whether `out` currently holds `song`.
    loaded: bool,
    paused_at: Instant,
    fade: (Fade, f32, f32),
    measure: Sender<PathBuf>,
    /// Measured songs; `None` while waiting or when it didn't work.
    measured: HashMap<PathBuf, Option<Arc<Loudness>>>,
    /// Position at which the next song comes in, when known.
    mix_at: Option<f32>,
    /// Last playback position and when it was first seen.
    last_moved: (Duration, Instant),
}

impl Core {
    fn run(mut self) {
        loop {
            let wait = if self.playing {
                // Wake up right on time for a fade.
                let left = self.mix_at.map_or(1.0, |at| at - self.now().as_secs_f32());
                Duration::from_secs_f32(left.clamp(0.002, 0.05))
            } else if self.out.is_some() {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(3600)
            };
            match self.rx.recv_timeout(wait) {
                Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    if let Some(out) = &self.out {
                        out.pause(gain(self.volume));
                    }
                    return;
                }
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick();
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Order(songs) => self.queue.set_order(songs),
            Cmd::Cue(song, at) => {
                if self.song.is_none() {
                    // It may be outside the chosen playlist; that's fine.
                    self.queue.select(&song);
                    self.secs = song.secs;
                    self.song = Some(song);
                    self.position = Duration::from_secs_f32(at.max(0.0));
                    self.announce_song();
                    self.publish(None);
                }
            }
            Cmd::PlaySong(song) => {
                if self.queue.select(&song) {
                    self.start(song);
                }
            }
            Cmd::Play => self.resume(),
            Cmd::Pause => self.pause(),
            Cmd::Toggle => if self.playing { self.pause() } else { self.resume() },
            Cmd::Next => match self.queue.next() {
                Some(s) => self.start(s),
                None => self.stop_at_end(),
            },
            Cmd::Previous => {
                // Like most players: go to the start first, then to the previous song.
                if self.now().as_secs_f32() > 3.0 && self.song.is_some() {
                    self.seek(0.0);
                } else if let Some(s) = self.queue.previous() {
                    self.start(s);
                }
            }
            Cmd::SeekTo(t) => self.seek(t),
            Cmd::SeekBy(d) => self.seek(self.now().as_secs_f32() + d),
            Cmd::Volume(v) => {
                self.volume = v;
                if let Some(out) = &self.out {
                    out.set_volume(gain(v));
                }
            }
            Cmd::Shuffle(on) => {
                self.queue.set_shuffle(on);
                self.publish(None);
            }
            Cmd::Repeat(r) => {
                self.queue.repeat = r;
                self.publish(None);
            }
            Cmd::Fade(fade, secs, overlap) => self.fade = (fade, secs, overlap),
            Cmd::Measured(path, loudness) => {
                self.measured.insert(path, loudness.map(Arc::new));
            }
            Cmd::Quit => {}
        }
    }

    fn now(&self) -> Duration {
        match &self.out {
            Some(out) if self.loaded => out.position(),
            _ => self.position,
        }
    }

    fn tick(&mut self) {
        let Some(out) = &self.out else { return };
        let now = out.position();
        if !self.playing || !self.loaded || now != self.last_moved.0 {
            self.last_moved = (now, Instant::now());
        }
        // While playing, a position that stands still means a dead device.
        let stuck = self.last_moved.1.elapsed() > STUCK_AFTER && !out.finished();
        if out.is_lost() || stuck {
            // Headphones unplugged or another default device chosen: carry on there.
            self.position = self.now();
            self.loaded = false;
            self.out = None;
            self.last_moved.1 = Instant::now();
            if self.playing {
                std::thread::sleep(Duration::from_millis(200));
                self.load_and_play();
            }
        } else if self.playing && self.loaded && out.finished() {
            let again = if self.queue.repeat == Repeat::One { self.song.clone() } else { self.queue.next() };
            match again {
                Some(s) => self.start(s),
                None => self.stop_at_end(),
            }
        } else if self.playing && self.loaded {
            self.fade_when_due();
        } else if !self.playing && self.paused_at.elapsed() > RELEASE_AFTER {
            self.position = self.now();
            self.loaded = false;
            self.out = None;
        }
    }

    fn fade_when_due(&mut self) {
        self.mix_at = None;
        let (fade, secs, overlap) = self.fade;
        let secs = if fade == Fade::Auto { overlap } else { secs };
        let Some(song) = self.song.clone().filter(|_| fade != Fade::Off) else { return };
        let next = if self.queue.repeat == Repeat::One { Some(song.clone()) } else { self.queue.upcoming() };
        let Some(next) = next else { return };
        let (Some(ends), Some(starts)) = (self.loudness_of(&song.audio), self.loudness_of(&next.audio)) else { return };
        let Some(mix) = Mix::plan(fade, secs, &ends, &starts) else { return };
        if self.now().as_secs_f32() < mix.at {
            self.mix_at = Some(mix.at);
            return;
        }
        if self.queue.repeat != Repeat::One {
            self.queue.next();
        }
        let Some(out) = &mut self.out else { return };
        match out.mix_into(&next.audio, &mix, gain(self.volume)) {
            Ok(length) => {
                self.secs = length.map_or(next.secs, |l| l.as_secs_f32());
                self.song = Some(next);
                self.announce_song();
                self.publish(None);
            }
            // Let the usual path deal with a broken song or device.
            Err(_) => self.start(next),
        }
    }

    /// How loud the ends of a song are, if known; otherwise go and find out.
    fn loudness_of(&mut self, path: &Path) -> Option<Arc<Loudness>> {
        if let Some(known) = self.measured.get(path) {
            return known.clone();
        }
        if self.measured.len() > 200 {
            self.measured.clear();
        }
        self.measured.insert(path.to_path_buf(), None);
        let _ = self.measure.send(path.to_path_buf());
        None
    }

    fn start(&mut self, song: Arc<Song>) {
        self.secs = song.secs;
        self.song = Some(song);
        self.position = Duration::ZERO;
        self.loaded = false;
        self.load_and_play();
    }

    /// Load the current song at `position` and play it, skipping broken songs.
    fn load_and_play(&mut self) {
        let mut problem = None;
        for _ in 0..10 {
            let Some(song) = self.song.clone() else { return };
            if self.out.is_none() {
                match Output::open() {
                    Ok(out) => self.out = Some(out),
                    Err(e) => return self.fail(format!("No sound device available ({e})")),
                }
            }
            let out = self.out.as_mut().unwrap();
            match out.load(&song.audio, self.position, gain(self.volume), true) {
                Ok(length) => {
                    self.loaded = true;
                    self.playing = true;
                    if let Some(l) = length.filter(|l| !l.is_zero()) {
                        self.secs = l.as_secs_f32();
                    }
                    self.announce_song();
                    return self.publish(problem);
                }
                Err(LoadError::Device(e)) => {
                    self.out = None;
                    problem = Some(e);
                }
                Err(LoadError::Song(e)) => {
                    problem = Some(format!("Skipped \"{}\": {e}", song.title));
                    match self.queue.next() {
                        Some(s) => {
                            self.secs = s.secs;
                            self.song = Some(s);
                            self.position = Duration::ZERO;
                        }
                        None => break,
                    }
                }
            }
        }
        self.fail(problem.unwrap_or_default());
    }

    fn fail(&mut self, message: String) {
        self.playing = false;
        self.loaded = false;
        self.paused_at = Instant::now();
        if let Some(out) = &self.out {
            out.pause(gain(self.volume));
        }
        self.publish(Some(message));
    }

    fn resume(&mut self) {
        if self.playing {
            return;
        }
        match (&self.out, &self.song) {
            (_, None) => {
                if let Some(s) = self.queue.next() {
                    self.start(s);
                }
            }
            (Some(out), Some(_)) if self.loaded && !out.is_lost() => {
                out.play();
                self.playing = true;
                self.publish(None);
            }
            _ => self.load_and_play(),
        }
    }

    fn pause(&mut self) {
        if !self.playing {
            return;
        }
        if let Some(out) = &self.out {
            out.pause(gain(self.volume));
        }
        self.playing = false;
        self.paused_at = Instant::now();
        self.publish(None);
    }

    fn stop_at_end(&mut self) {
        self.playing = false;
        self.loaded = false;
        self.position = Duration::ZERO;
        self.paused_at = Instant::now();
        if let Some(out) = &self.out {
            out.pause(gain(self.volume));
        }
        self.publish(None);
    }

    fn seek(&mut self, to: f32) {
        let Some(song) = self.song.clone() else { return };
        let end = if self.secs > 0.0 { (self.secs - 0.25).max(0.0) } else { f32::MAX };
        self.position = Duration::from_secs_f32(to.clamp(0.0, end.min(86_400.0)));
        self.loaded = false;
        if self.playing {
            if let Some(out) = &mut self.out
                && out.load(&song.audio, self.position, gain(self.volume), true).is_ok()
            {
                self.loaded = true;
            } else {
                return self.load_and_play();
            }
        }
        self.publish(None);
    }

    fn announce_song(&mut self) {
        if let (Some(media), Some(song)) = (&mut self.media, &self.song) {
            media.song(song, self.secs);
        }
    }

    fn publish(&mut self, error: Option<String>) {
        let position = self.now();
        {
            let mut s = self.state.lock().unwrap();
            s.song = self.song.clone();
            s.playing = self.playing;
            s.secs = self.secs;
            s.shuffle = self.queue.shuffle;
            s.repeat = self.queue.repeat;
            s.position = position.as_secs_f32();
            s.at = Instant::now();
            s.error = error;
        }
        if let Some(media) = &mut self.media {
            media.state(self.playing, position);
        }
        (self.wake)();
    }
}

/// Slider position to loudness; squared feels even to the ear.
fn gain(volume: f32) -> f32 {
    volume * volume
}
