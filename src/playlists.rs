//! Reads the game's playlists, the way BeatSaberPlaylistsLib does: `.bplist` and
//! `.json` files whose songs are identified by map hash (or `custom_level_<hash>`).

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Playlist {
    pub path: PathBuf,
    /// Folder inside Playlists, "" at the top level.
    pub folder: String,
    pub title: String,
    /// Upper-case map hashes in playlist order, each once.
    pub hashes: Vec<String>,
}

#[derive(Deserialize)]
struct File {
    #[serde(rename = "playlistTitle", default)]
    title: Option<String>,
    #[serde(default)]
    songs: Option<Vec<Entry>>,
}
#[derive(Deserialize)]
struct Entry {
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    levelid: Option<String>,
}

/// All playlists of the game that `custom_levels` belongs to.
pub fn read_all(custom_levels: &Path) -> Vec<Playlist> {
    let mut out = Vec::new();
    if let Some(game) = custom_levels.parent().and_then(Path::parent) {
        read_dir(&game.join("Playlists"), "", 0, &mut out);
    }
    out
}

fn read_dir(dir: &Path, folder: &str, depth: u32, out: &mut Vec<Playlist>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    let is = |p: &Path, ext: &str| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) || p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(format!(".{ext}")));
    // The mods' own marker for "not a playlist folder".
    if depth > 0 && entries.iter().any(|p| is(p, "plignore")) {
        return;
    }
    entries.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    let (dirs, files): (Vec<_>, Vec<_>) = entries.into_iter().partition(|p| p.is_dir());
    for path in files {
        if (is(&path, "bplist") || is(&path, "json"))
            && let Some(list) = fs::read(&path).ok().and_then(|raw| parse(&raw, &path, folder))
        {
            out.push(list);
        }
    }
    if depth < 5 {
        for d in dirs {
            let name = d.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let inner = if folder.is_empty() { name } else { format!("{folder} / {name}") };
            read_dir(&d, &inner, depth + 1, out);
        }
    }
}

fn parse(raw: &[u8], path: &Path, folder: &str) -> Option<Playlist> {
    let text = String::from_utf8_lossy(raw);
    let file: File = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let mut seen = HashSet::new();
    let hashes = file
        .songs?
        .into_iter()
        .filter_map(|s| {
            let hash = s.hash.filter(|h| !h.trim().is_empty()).or_else(|| {
                let id = s.levelid?.to_uppercase();
                id.strip_prefix("CUSTOM_LEVEL_").map(str::to_string)
            })?;
            Some(hash.trim().to_uppercase())
        })
        .filter(|h| seen.insert(h.clone()))
        .collect();
    let title = file.title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    let title = title.unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
    Some(Playlist { path: path.to_path_buf(), folder: folder.into(), title, hashes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_hashes_and_level_ids_once_in_order() {
        let raw = "\u{feff}{\"playlistTitle\":\" Mix \",\"image\":\"base64,AAAA\",\"songs\":[{\"hash\":\"ab\"},{\"levelid\":\"custom_level_CD\"},{\"hash\":\"AB\",\"levelid\":\"custom_level_AB\"},{\"levelid\":\"Magic\"}]}";
        let p = parse(raw.as_bytes(), Path::new("x.bplist"), "f").unwrap();
        assert_eq!((p.title.as_str(), p.hashes), ("Mix", vec!["AB".to_string(), "CD".to_string()]));
        assert!(parse(b"{\"a\":1}", Path::new("x.json"), "").is_none());
    }
}
