//! The system's media controls (SMTC on Windows, MPRIS on Linux): keyboard media
//! keys, headset buttons and the playing song in the volume flyout or panel.

use crate::library::Song;
use crate::player::Cmd;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// Talks to the system on a thread of its own, so a slow cover can't stall playback.
pub struct Media {
    #[cfg(any(windows, target_os = "linux"))]
    updates: Sender<Update>,
}

#[cfg(any(windows, target_os = "linux"))]
struct Update {
    song: Option<(std::sync::Arc<Song>, f32)>,
    state: Option<(bool, Duration)>,
}

#[cfg(any(windows, target_os = "linux"))]
impl Media {
    pub fn new(hwnd: isize, tx: Sender<Cmd>, default_cover: PathBuf) -> Result<Self, String> {
        let mut inner = Controls::new(hwnd, tx, default_cover)?;
        let (updates, rx) = std::sync::mpsc::channel::<Update>();
        std::thread::Builder::new()
            .name("media controls".into())
            .spawn(move || {
                while let Ok(mut now) = rx.recv() {
                    // Skipping quickly? Only the latest matters.
                    while let Ok(newer) = rx.try_recv() {
                        now.song = newer.song.or(now.song);
                        now.state = newer.state.or(now.state);
                    }
                    if let Some((song, secs)) = now.song {
                        inner.song(&song, secs);
                    }
                    if let Some((playing, position)) = now.state {
                        inner.state(playing, position);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { updates })
    }
    pub fn song(&mut self, song: &std::sync::Arc<Song>, secs: f32) {
        let _ = self.updates.send(Update { song: Some((song.clone(), secs)), state: None });
    }
    pub fn state(&mut self, playing: bool, position: Duration) {
        let _ = self.updates.send(Update { song: None, state: Some((playing, position)) });
    }
}

#[cfg(any(windows, target_os = "linux"))]
struct Controls {
    controls: souvlaki::MediaControls,
    default_cover: PathBuf,
}

#[cfg(any(windows, target_os = "linux"))]
impl Controls {
    fn new(hwnd: isize, tx: Sender<Cmd>, default_cover: PathBuf) -> Result<Self, String> {
        use souvlaki::{MediaControlEvent as E, SeekDirection};
        let mut controls = souvlaki::MediaControls::new(souvlaki::PlatformConfig {
            dbus_name: "sabertunes",
            display_name: "SaberTunes",
            hwnd: cfg!(windows).then_some(hwnd as *mut _),
        })
        .map_err(|e| e.to_string())?;
        controls
            .attach(move |event| {
                let cmd = match event {
                    E::Play => Cmd::Play,
                    E::Pause | E::Stop => Cmd::Pause,
                    E::Toggle => Cmd::Toggle,
                    E::Next => Cmd::Next,
                    E::Previous => Cmd::Previous,
                    E::Seek(SeekDirection::Forward) => Cmd::SeekBy(10.0),
                    E::Seek(SeekDirection::Backward) => Cmd::SeekBy(-10.0),
                    E::SetPosition(p) => Cmd::SeekTo(p.0.as_secs_f32()),
                    _ => return,
                };
                let _ = tx.send(cmd);
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { controls, default_cover })
    }

    fn song(&mut self, song: &Song, secs: f32) {
        let url = |p: &PathBuf| cover_url(&p.to_string_lossy());
        let covers = [song.cover.as_ref().map(url), Some(url(&self.default_cover)), None];
        for cover in covers.iter().skip_while(|c| c.is_none()) {
            let done = self.controls.set_metadata(souvlaki::MediaMetadata {
                title: Some(&song.title),
                artist: Some(&song.artist),
                album: Some(""),
                cover_url: cover.as_deref(),
                duration: Some(Duration::from_secs_f32(secs.max(0.0))),
            });
            if done.is_ok() {
                break;
            }
        }
    }

    fn state(&mut self, playing: bool, position: Duration) {
        let progress = Some(souvlaki::MediaPosition(position));
        let _ = self.controls.set_playback(if playing {
            souvlaki::MediaPlayback::Playing { progress }
        } else {
            souvlaki::MediaPlayback::Paused { progress }
        });
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
impl Media {
    pub fn new(_: isize, _: Sender<Cmd>, _: PathBuf) -> Result<Self, String> {
        Ok(Self {})
    }
    pub fn song(&mut self, _: &Song, _: f32) {}
    pub fn state(&mut self, _: bool, _: Duration) {}
}

/// Windows wants plain back-slashed paths here; others want a real URL.
#[cfg(any(windows, target_os = "linux"))]
fn cover_url(path: &str) -> String {
    if cfg!(windows) {
        return format!("file://{}", path.replace('/', "\\"));
    }
    let safe = |b: u8| b.is_ascii_alphanumeric() || b"/-_.~".contains(&b);
    path.bytes().fold("file://".to_string(), |url, b| if safe(b) { url + &(b as char).to_string() } else { format!("{url}%{b:02X}") })
}

/// Plan B when Windows' media controls can't be set up: grab the media keys
/// directly. Returns false if another program already holds them.
#[cfg(windows)]
pub fn grab_keys(tx: Sender<Cmd>) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_NOREPEAT, RegisterHotKey, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, GetMessageW, HWND_MESSAGE, MSG, WM_HOTKEY};
    use std::ptr::{null, null_mut};
    let (ok_tx, ok_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let keys = [VK_MEDIA_PLAY_PAUSE, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP];
        // SAFETY: an invisible stock window owned by this thread receives the hotkeys.
        unsafe {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let window = CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), null_mut(), null());
            let got = (0..4).filter(|&i| RegisterHotKey(window, i, MOD_NOREPEAT, keys[i as usize] as u32) != 0).count();
            let _ = ok_tx.send(!window.is_null() && got == 4);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                if msg.message == WM_HOTKEY {
                    let cmd = match msg.wParam {
                        0 => Cmd::Toggle,
                        1 => Cmd::Next,
                        2 => Cmd::Previous,
                        _ => Cmd::Pause,
                    };
                    let _ = tx.send(cmd);
                }
            }
        }
    });
    ok_rx.recv().unwrap_or(false)
}
#[cfg(not(windows))]
pub fn grab_keys(_: Sender<Cmd>) -> bool {
    false
}
