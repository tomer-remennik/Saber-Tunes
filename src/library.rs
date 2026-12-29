//! Finds and reads custom songs. Everything here only ever *reads* the game folder.

use crate::playlists::{self, Playlist};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Song {
    pub audio: PathBuf,
    pub cover: Option<PathBuf>,
    pub title: String,
    pub subtitle: String,
    pub artist: String,
    pub mapper: String,
    /// Length in seconds, 0 when unknown.
    pub secs: f32,
    /// When the map folder was created (unix seconds).
    pub added: u64,
    /// The map hash that playlists refer to, upper case.
    pub hash: String,
    /// Audio of every map this stands for, when several were merged.
    #[serde(skip)]
    pub copies: Vec<PathBuf>,
    /// Lower-case text used for searching.
    #[serde(skip)]
    pub haystack: String,
}

impl Song {
    /// Is this the same entry, even if one of them has more maps merged into it?
    pub fn is(&self, other: &Song) -> bool {
        self.audio == other.audio || self.copies.contains(&other.audio) || other.copies.contains(&self.audio)
    }
}

/// Remembers what each folder contained so later starts are instant.
#[derive(Default, Serialize, Deserialize)]
pub struct Index {
    pub root: PathBuf,
    folders: HashMap<String, Folder>,
    pub playlists: Vec<Playlist>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Folder {
    modified: u64,
    songs: Vec<Song>,
}

impl Index {
    pub fn load(path: &Path) -> Option<Self> {
        let mut index: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        for s in index.folders.values_mut().flat_map(|f| &mut f.songs) {
            s.haystack = haystack(s);
        }
        Some(index)
    }
    pub fn save(&self, path: &Path) {
        if let Ok(json) = serde_json::to_vec(self) {
            crate::config::write_atomic(path, &json);
        }
    }
    pub fn songs(&self) -> Vec<Arc<Song>> {
        self.folders.values().flat_map(|f| f.songs.iter().cloned().map(Arc::new)).collect()
    }
}

/// Turn what the user typed or picked into the custom songs folder. Takes the
/// game folder, `Beat Saber_Data`, `CustomLevels`, or Beat Saber.exe itself.
pub fn resolve(typed: &str) -> Result<PathBuf, String> {
    // "Copy as path" in Explorer adds quotes.
    let typed = typed.trim().trim_matches('"').trim();
    let mut path = PathBuf::from(typed);
    if typed.is_empty() {
        return Err("Enter the folder Beat Saber is installed in.".into());
    }
    if path.is_file() {
        path.pop();
    }
    if !path.is_absolute() || !path.is_dir() {
        return Err("That folder doesn't exist.".into());
    }
    // Rebuilding from components drops doubled and trailing slashes.
    let path: PathBuf = path.components().collect();
    for sub in [&["Beat Saber_Data", "CustomLevels"][..], &["CustomLevels"]] {
        let songs = sub.iter().fold(path.clone(), |p, s| p.join(s));
        if songs.is_dir() {
            return Ok(songs);
        }
    }
    let has_maps = || {
        let inside = |e: fs::DirEntry| fs::read_dir(e.path()).into_iter().flatten().flatten().any(|f| f.file_name().eq_ignore_ascii_case("info.dat"));
        fs::read_dir(&path).into_iter().flatten().flatten().any(inside)
    };
    if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("CustomLevels")) || has_maps() {
        return Ok(path);
    }
    Err("There's no Beat Saber_Data\\CustomLevels in that folder.".into())
}

/// The installation a songs folder belongs to, for showing in the settings.
pub fn game_folder(songs: &Path) -> &Path {
    match songs.parent() {
        Some(data) if data.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Beat Saber_Data")) => data.parent().unwrap_or(songs),
        _ => songs,
    }
}

/// Best guess at the custom songs folder for the first run.
pub fn detect() -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let instances = Path::new(&home).join("BSManager").join("BSInstances");
        let mut others: Vec<_> = fs::read_dir(&instances).into_iter().flatten().flatten().map(|e| e.path()).collect();
        // Newest version first: 1.40.8 before 1.39.1 before 1.9.0.
        others.sort_by_key(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            name.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect::<Vec<u64>>()
        });
        found.extend(others.into_iter().rev());
    }
    let mut steam: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        steam.extend(["C:/Program Files (x86)/Steam", "D:/SteamLibrary", "E:/SteamLibrary", "D:/Steam"].map(PathBuf::from));
    } else if let Some(home) = std::env::var_os("HOME") {
        // Regular, older and Flatpak Steam.
        let places = [".local/share/Steam", ".steam/steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"];
        steam.extend(places.map(|p| Path::new(&home).join(p)));
    }
    found.extend(steam.into_iter().map(|s| s.join("steamapps/common/Beat Saber")));
    found
        .into_iter()
        .map(|p| p.join("Beat Saber_Data").join("CustomLevels"))
        .find(|p| fs::read_dir(p).is_ok_and(|mut d| d.next().is_some()))
}


#[cfg(test)]
pub fn scan(root: &Path, old: Option<&Index>, progress: impl Fn(usize) + Sync) -> Vec<Arc<Song>> {
    scan_index(root, old, progress).map(|i| i.songs()).unwrap_or_default()
}

/// Scan `root`, reusing entries of `old` whose folder has not changed.
pub fn scan_index(root: &Path, old: Option<&Index>, progress: impl Fn(usize) + Sync) -> std::io::Result<Index> {
    let old = old.filter(|o| o.root == root);
    let mut todo: Vec<(PathBuf, String, u64)> = Vec::new();
    let mut folders = HashMap::new();
    for entry in fs::read_dir(root)?.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        // Linked folders report the link itself; look at what they point to.
        let meta = if meta.is_symlink() { fs::metadata(entry.path()).unwrap_or(meta) } else { meta };
        if !meta.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let modified = unix(meta.modified());
        match old.and_then(|o| o.folders.get(&name)) {
            Some(f) if f.modified == modified => {
                folders.insert(name, f.clone());
            }
            _ => todo.push((entry.path(), name, modified)),
        }
    }

    let known = if todo.is_empty() { Known::default() } else { Known::load(root) };
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(folders.len());
    let results = Mutex::new(folders);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some((path, name, modified)) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let mut songs = Vec::new();
                    let hash = known.hashes.get(name).map(|h| (h.clone(), known.hashes_from));
                    read_folder(path, known.secs.get(name).copied(), hash, 0, &mut songs);
                    results.lock().unwrap().insert(name.clone(), Folder { modified: *modified, songs });
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if n % 100 == 0 {
                        progress(n);
                    }
                }
            });
        }
    });
    Ok(Index { root: root.to_path_buf(), folders: results.into_inner().unwrap(), playlists: playlists::read_all(root) })
}

fn read_folder(dir: &Path, known_secs: Option<f32>, known_hash: Option<(String, u64)>, depth: u32, out: &mut Vec<Song>) {
    let entries: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
    let info = entries.iter().find(|e| e.file_name().eq_ignore_ascii_case("info.dat"));
    let Some(info) = info else {
        // Some maps are zipped with an extra folder inside; the game looks there too.
        if depth < 2 {
            for e in entries.iter().filter(|e| e.path().is_dir()) {
                read_folder(&e.path(), None, None, depth + 1, out);
            }
        }
        return;
    };
    let Ok(raw) = fs::read(info.path()) else { return };
    let Some((mut song, parts)) = parse_info(dir, &raw) else { return };
    if !song.audio.is_file() {
        return;
    }
    if song.title.is_empty() {
        song.title = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
    if let Some(s) = known_secs.filter(|s| *s > 0.0) {
        song.secs = s;
    } else if song.secs <= 0.0 {
        song.secs = audio_length(&song.audio).unwrap_or(0.0);
    }
    song.added = fs::metadata(dir).map(|m| unix(m.created().or_else(|_| m.modified()))).unwrap_or(0);
    // SongCore's hash holds as long as no level file is newer than its notes.
    let is_level = |e: &&fs::DirEntry| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("dat"));
    let newest = entries.iter().filter(is_level).filter_map(|e| e.metadata().ok()).map(|m| unix(m.modified())).max().unwrap_or(0);
    let known_hash = known_hash.filter(|(_, from)| newest < *from).map(|(h, _)| h);
    song.hash = known_hash.unwrap_or_else(|| map_hash(dir, &raw, &parts));
    song.haystack = haystack(&song);
    out.push(song);
}

/// Same recipe as SongCore: SHA-1 over info.dat followed by the level files in
/// the order info.dat lists them.
fn map_hash(dir: &Path, info: &[u8], parts: &[String]) -> String {
    let mut sha = Sha1::new();
    sha.update(info);
    for data in parts.iter().filter_map(|p| fs::read(inside(dir, p)?).ok()) {
        sha.update(&data);
    }
    sha.finalize().iter().map(|b| format!("{b:02X}")).collect()
}

/// Understands both the classic (v2) and the newer (v4) info.dat layout. Also
/// returns the names of the level files, for [`map_hash`].
fn parse_info(dir: &Path, raw: &[u8]) -> Option<(Song, Vec<String>)> {
    let text = String::from_utf8_lossy(raw);
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let get = |ptr: &str| v.pointer(ptr).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let v2 = v.get("_songFilename").is_some();
    let (audio, cover, title, subtitle, artist, mapper) = if v2 {
        (get("/_songFilename"), get("/_coverImageFilename"), get("/_songName"), get("/_songSubName"), get("/_songAuthorName"), get("/_levelAuthorName"))
    } else {
        let mut mappers: Vec<&str> = Vec::new();
        for d in v.get("difficultyBeatmaps").and_then(|d| d.as_array()).into_iter().flatten() {
            for m in d.pointer("/beatmapAuthors/mappers").and_then(|m| m.as_array()).into_iter().flatten() {
                if let Some(m) = m.as_str().filter(|m| !mappers.contains(m)) {
                    mappers.push(m);
                }
            }
        }
        (get("/audio/songFilename"), get("/coverImageFilename"), get("/song/title"), get("/song/subTitle"), get("/song/author"), mappers.join(", "))
    };
    let audio = any_case(inside(dir, &audio)?);
    let cover = inside(dir, &cover).map(any_case).filter(|c| c.is_file());
    let list = |v: &serde_json::Value, key: &str| v.get(key).and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let name = |v: &serde_json::Value, key: &str| v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let parts: Vec<String> = if v2 {
        list(&v, "_difficultyBeatmapSets").iter().flat_map(|set| list(set, "_difficultyBeatmaps")).map(|d| name(&d, "_beatmapFilename")).collect()
    } else {
        std::iter::once(get("/audio/audioDataFilename"))
            .chain(list(&v, "difficultyBeatmaps").iter().flat_map(|d| [name(d, "beatmapDataFilename"), name(d, "lightshowDataFilename")]))
            .collect()
    };
    let song = Song {
        audio,
        cover, title, subtitle, artist, mapper,
        secs: v.pointer("/audio/songDuration").and_then(|d| d.as_f64()).unwrap_or(0.0) as f32,
        ..Default::default()
    };
    Some((song, parts))
}

/// Windows doesn't care about capitals in file names, so some maps get them wrong.
fn any_case(path: PathBuf) -> PathBuf {
    if cfg!(windows) || path.exists() {
        return path;
    }
    let entries = path.parent().and_then(|d| fs::read_dir(d).ok()).into_iter().flatten().flatten();
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    entries.map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase() == name)).unwrap_or(path)
}

/// Maps come from the internet, so a file name in one must stay inside its folder.
fn inside(dir: &Path, name: &str) -> Option<PathBuf> {
    use std::path::Component;
    let plain = !name.is_empty() && Path::new(name).components().all(|c| matches!(c, Component::Normal(_)));
    plain.then(|| dir.join(name))
}

/// SongCore already measured and hashed every song; borrow its notes when present.
#[derive(Default)]
struct Known {
    secs: HashMap<String, f32>,
    hashes: HashMap<String, String>,
    /// When the hashes were written. Maps edited after that are hashed anew.
    hashes_from: u64,
}

impl Known {
    fn load(root: &Path) -> Self {
        #[derive(Deserialize)]
        struct Audio {
            duration: f32,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Hash {
            song_hash: String,
        }
        let Some(game) = root.parent().and_then(Path::parent) else { return Self::default() };
        let notes = game.join("UserData/SongCore");
        let hashes = notes.join("SongHashData.dat");
        Self {
            secs: by_folder::<Audio>(&notes.join("SongDurationCache.dat")).map(|(k, v)| (k, v.duration)).collect(),
            hashes_from: unix(fs::metadata(&hashes).and_then(|m| m.modified())),
            hashes: by_folder::<Hash>(&hashes).map(|(k, v)| (k, v.song_hash.to_uppercase())).collect(),
        }
    }
}

/// Entries of a SongCore cache that are about CustomLevels, by folder name.
fn by_folder<T: serde::de::DeserializeOwned>(file: &Path) -> impl Iterator<Item = (String, T)> {
    let raw = fs::read(file).unwrap_or_default();
    let text = String::from_utf8_lossy(&raw);
    let map: HashMap<String, T> = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_default();
    map.into_iter().filter_map(|(k, v)| {
        let k = k.replace('\\', "/");
        let (parent, name) = k.rsplit_once('/')?;
        parent.ends_with("/CustomLevels").then(|| (name.to_string(), v))
    })
}

/// Song length straight from the Ogg headers (or a WAV header).
fn audio_length(path: &Path) -> Option<f32> {
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut head = vec![0; 4096.min(len as usize)];
    f.read_exact(&mut head).ok()?;
    if head.starts_with(b"RIFF") {
        let fmt = find(&head, b"fmt ")?;
        let bytes_per_sec = u32::from_le_bytes(head.get(fmt + 16..fmt + 20)?.try_into().ok()?);
        return (bytes_per_sec > 0).then(|| len as f32 / bytes_per_sec as f32);
    }
    let id = find(&head, b"\x01vorbis")?;
    let rate = u32::from_le_bytes(head.get(id + 12..id + 16)?.try_into().ok()?);
    let start = len.saturating_sub(70_000);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    let page = tail.windows(4).rposition(|w| w == b"OggS")?;
    let samples = u64::from_le_bytes(tail.get(page + 6..page + 14)?.try_into().ok()?);
    (rate > 0 && samples < u64::MAX / 2).then(|| (samples as f64 / rate as f64) as f32)
}

fn find(data: &[u8], what: &[u8]) -> Option<usize> {
    data.windows(what.len()).position(|w| w == what)
}
fn unix(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}
fn haystack(s: &Song) -> String {
    format!("{} {} {} {}", s.title, s.subtitle, s.artist, s.mapper).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our hashes must equal SongCore's, or playlists wouldn't match.
    #[test]
    fn hashes_match_songcore() {
        let Some(root) = std::env::var_os("SABERTUNES_HASH_DIR").map(PathBuf::from) else { return };
        let known = Known::load(&root);
        let mut checked = 0;
        for e in fs::read_dir(&root).unwrap().flatten() {
            let mut out = Vec::new();
            read_folder(&e.path(), Some(1.0), None, 0, &mut out);
            let Some(want) = known.hashes.get(&*e.file_name().to_string_lossy()) else { continue };
            for s in out {
                assert_eq!(&s.hash, want, "{:?}", e.file_name());
                checked += 1;
            }
        }
        println!("{checked} hashes match");
        assert!(checked > 0);
    }

    #[test]
    fn resolves_any_way_of_naming_the_installation() {
        let game = std::env::temp_dir().join(format!("sabertunes-test-{}", std::process::id())).join("1.40.8");
        let songs = game.join("Beat Saber_Data").join("CustomLevels");
        fs::create_dir_all(&songs).unwrap();
        fs::write(game.join("Beat Saber.exe"), "").unwrap();
        let text = |p: &Path| p.display().to_string();
        for typed in [text(&game), format!(" \"{}\" ", text(&game)), text(&game) + "/", text(&game.join("Beat Saber.exe")), text(songs.parent().unwrap()), text(&songs)] {
            assert_eq!(resolve(&typed).as_ref(), Ok(&songs), "{typed}");
        }
        assert_eq!(game_folder(&songs), game);
        for typed in ["".to_string(), "nope".into(), text(&game.join("missing")), text(game.parent().unwrap())] {
            assert!(resolve(&typed).is_err(), "{typed}");
        }
        fs::remove_dir_all(game.parent().unwrap()).unwrap();
    }

    #[test]
    fn parses_v4() {
        let raw = "\u{feff}{\"version\":\"4.0.1\",\"song\":{\"title\":\"T\",\"subTitle\":\"\",\"author\":\"A\"},\"audio\":{\"songFilename\":\"song.egg\",\"songDuration\":193.4},\"coverImageFilename\":\"c.png\",\"difficultyBeatmaps\":[{\"beatmapAuthors\":{\"mappers\":[\"M\",\"N\"]}},{\"beatmapAuthors\":{\"mappers\":[\"M\"]}}]}";
        let (s, _) = parse_info(Path::new("/x"), raw.as_bytes()).unwrap();
        assert_eq!((s.title.as_str(), s.artist.as_str(), s.mapper.as_str(), s.secs), ("T", "A", "M, N", 193.4));
        assert_eq!(s.audio, Path::new("/x/song.egg"));
        assert!(inside(Path::new("/x"), "../../y.egg").is_none() && inside(Path::new("/x"), "/y.egg").is_none());
    }
}
