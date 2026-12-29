//! Shows maps of the same song as one song.

use crate::library::Song;
use crate::sound::Pair;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Which songs belong together, by the path of their audio.
#[derive(Default)]
pub struct Groups(HashMap<PathBuf, usize>);

impl Groups {
    /// Songs belong together when they sound the same, or when title, subtitle
    /// and artist are the same. (Remixes often differ only in the subtitle;
    /// for those it is the sound that decides.)
    pub fn find(songs: &[Arc<Song>], sound: &[Pair]) -> Self {
        let mut parent: Vec<usize> = (0..songs.len()).collect();
        fn root(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        let index: HashMap<&Path, usize> = songs.iter().enumerate().map(|(i, s)| (s.audio.as_path(), i)).collect();
        for (a, b) in sound {
            if let (Some(&a), Some(&b)) = (index.get(a.as_path()), index.get(b.as_path())) {
                let (a, b) = (root(&mut parent, a), root(&mut parent, b));
                parent[a] = b;
            }
        }
        let plain = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        let mut names: HashMap<[String; 3], usize> = HashMap::new();
        for (i, s) in songs.iter().enumerate().filter(|(_, s)| !s.artist.trim().is_empty()) {
            let first = *names.entry([plain(&s.title), plain(&s.artist), plain(&s.subtitle)]).or_insert(i);
            let (a, b) = (root(&mut parent, first), root(&mut parent, i));
            parent[b] = a;
        }
        Self((0..songs.len()).map(|i| (songs[i].audio.clone(), root(&mut parent, i))).collect())
    }

    /// One song per group, where its first map was. Only looks at `songs`, so
    /// in a playlist only the playlist's own maps count.
    pub fn merge(&self, songs: Vec<Arc<Song>>) -> Vec<Arc<Song>> {
        let mut order: Vec<Vec<Arc<Song>>> = Vec::new();
        let mut place: HashMap<usize, usize> = HashMap::new();
        for song in songs {
            match self.0.get(&song.audio) {
                Some(group) => {
                    let at = *place.entry(*group).or_insert(order.len());
                    if at == order.len() {
                        order.push(Vec::new());
                    }
                    order[at].push(song);
                }
                None => order.push(vec![song]),
            }
        }
        order.into_iter().map(|maps| if maps.len() == 1 { maps[0].clone() } else { Arc::new(combine(&maps)) }).collect()
    }
}

/// The oldest map gives the name, cover and audio; everyone gets credit.
fn combine(maps: &[Arc<Song>]) -> Song {
    let first = maps.iter().min_by_key(|s| (map_id(s), s.added)).unwrap_or(&maps[0]);
    let mut song = Song::clone(first);
    song.copies = maps.iter().map(|s| s.audio.clone()).collect();
    song.mapper = mappers(maps);
    // A newly downloaded map brings its song back to the top of "Added".
    song.added = maps.iter().map(|s| s.added).max().unwrap_or(first.added);
    // Still findable under every name it has.
    let mut seen = HashSet::new();
    song.haystack = maps.iter().flat_map(|s| s.haystack.split_whitespace()).filter(|w| seen.insert(*w)).collect::<Vec<_>>().join(" ");
    song
}

/// Everyone who mapped the song, alphabetically.
fn mappers(maps: &[Arc<Song>]) -> String {
    let mut seen = HashSet::new();
    let mut names: Vec<String> = maps
        .iter()
        .flat_map(|s| s.mapper.replace(" & ", ",").split(',').map(|n| n.trim().trim_start_matches("& ").to_string()).collect::<Vec<_>>())
        .filter(|n| !n.is_empty() && seen.insert(n.to_lowercase()))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.join(", ")
}

/// Map folders start with the map's BeatSaver id, which counts up in base 16.
fn map_id(song: &Song) -> u64 {
    let folder = song.audio.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy();
    let id = folder.split([' ', '(']).next().unwrap_or("");
    if id.len() <= 6 { u64::from_str_radix(id, 16).unwrap_or(u64::MAX) } else { u64::MAX }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(folder: &str, title: &str, subtitle: &str, artist: &str, mapper: &str) -> Arc<Song> {
        let mut s = Song { audio: Path::new(folder).join("song.egg"), title: title.into(), subtitle: subtitle.into(), artist: artist.into(), mapper: mapper.into(), ..Default::default() };
        s.haystack = format!("{title} {artist} {mapper}").to_lowercase();
        Arc::new(s)
    }

    #[test]
    fn merges_and_follows_the_playlist() {
        let a = song("2f0 (Ghost - Zed)", "GHOST", "", "Camellia", "Zed & amy");
        let b = song("1a (Ghost - Bob)", "Ghost ", "", "camellia", "Bob, Amy");
        let vip = song("3 (Ghost VIP - X)", "GHOST", "(VIP)", "Camellia", "X");
        let c = song("4 (Gh8st - Cid)", "GH8ST", "", "Someone", "Cid");
        let blank1 = song("5 (Intro - A)", "Intro", "", "", "A");
        let blank2 = song("6 (Intro - B)", "Intro", "", "", "B");
        let all = vec![a.clone(), vip.clone(), b.clone(), c.clone(), blank1, blank2];
        let groups = Groups::find(&all, &[(b.audio.clone(), c.audio.clone())]);
        let merged = groups.merge(all);
        assert_eq!(merged.iter().map(|s| s.mapper.as_str()).collect::<Vec<_>>(), ["amy, Bob, Cid, Zed", "X", "A", "B"]);
        // Lowest map id: 4 < 1a < 2f0.
        assert_eq!((merged[0].title.as_str(), merged[0].copies.len()), ("GH8ST", 3));
        assert!(merged[0].haystack.contains("ghost") && merged[0].is(&a) && a.is(&merged[0]) && !merged[0].is(&vip));
        // A playlist with two of the three.
        let part = groups.merge(vec![a.clone(), b.clone()]);
        assert_eq!((part.len(), part[0].audio.clone(), part[0].mapper.as_str()), (1, b.audio.clone(), "amy, Bob, Zed"));
        assert!(part[0].is(&merged[0]));
        // And with just one: exactly that map.
        assert!(Arc::ptr_eq(&groups.merge(vec![a.clone()])[0], &a));
    }
}
