//! Settings, stored in the user's profile and never in the game folder.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Repeat {
    Off,
    All,
    One,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum SortBy {
    Title,
    Mapper,
    Added,
    Length,
}

/// How one song gives way to the next.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Fade {
    Off,
    /// Let the song end by itself, with the next one coming in underneath.
    #[default]
    Auto,
    /// Always the same length.
    Fixed,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub songs_folder: Option<PathBuf>,
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub fade: Fade,
    /// Length of a fixed fade, in seconds.
    pub fade_secs: f32,
    /// How long songs overlap in an automatic fade, in seconds.
    pub fade_overlap: f32,
    /// Show maps of the same song as one.
    pub merge: bool,
    pub sort: SortBy,
    pub descending: bool,
    pub last_song: Option<PathBuf>,
    pub last_position: f32,
    pub window: Option<[f32; 2]>,
    /// Selected playlist file, if any.
    pub playlist: Option<PathBuf>,
    /// Playlist folders unfolded in the sidebar.
    pub open_folders: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            songs_folder: None,
            volume: 0.6,
            shuffle: false,
            repeat: Repeat::All,
            fade: Fade::Auto,
            fade_secs: 5.0,
            fade_overlap: 5.0,
            merge: true,
            sort: SortBy::Added,
            descending: true,
            last_song: None,
            last_position: 0.0,
            window: None,
            playlist: None,
            open_folders: Vec::new(),
        }
    }
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("SaberTunes")
}

impl Config {
    pub fn load() -> Self {
        fs::read(dir().join("config.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            write_atomic(&dir().join("config.json"), &json);
        }
    }
}

pub fn write_atomic(path: &Path, data: &[u8]) {
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, data).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}
