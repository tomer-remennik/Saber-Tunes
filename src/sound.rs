//! Recognises maps that use the same song by how it sounds. Every song gets a
//! Chromaprint fingerprint (the method AcoustID is built on), and those are
//! compared with each other right here, so nothing leaves the computer.

use crate::library::Song;
use rusty_chromaprint::{Configuration, Fingerprinter};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// How much of a song is fingerprinted, in seconds.
const LISTEN: usize = 120;
/// Songs handled between two saves.
const BATCH: usize = 250;

// Measured on a library of 5,000 maps: copies of a song differ in under 12% of
// the bits, remixes and other versions in over 15% (unrelated songs: 50%).
const MOST_DIFFERENT: f32 = 0.15;
/// Share of the shorter fingerprint that must line up...
const LINED_UP: f32 = 0.85;
/// ...and how alike the lengths must be, so a medley isn't taken for its parts.
const LENGTH_RATIO: f32 = 0.7;

struct Print {
    path: String,
    secs: f32,
    items: Vec<u32>,
}

/// Two songs that sound the same, by the path of their audio.
pub type Pair = (PathBuf, PathBuf);

/// Pairs found on earlier runs.
pub fn known_pairs(dir: &Path) -> Vec<Pair> {
    fs::read(dir.join("same-sound.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Fingerprint the songs that are new and find what they match. Calls `report`
/// with (songs done, songs to do) and, whenever there are any, all pairs so far.
pub fn update(dir: &Path, songs: &[Arc<Song>], stop: &AtomicBool, report: impl Fn(usize, usize, Option<Vec<Pair>>) + Sync) {
    let store = dir.join("fingerprints.bin");
    let ids = store_ids(&store);
    let mut todo: Vec<&Arc<Song>> = songs.iter().filter(|s| !ids.contains(&id(s))).collect();
    if todo.is_empty() {
        return;
    }
    // Same order every time, whatever the map folders came back in.
    todo.sort_by(|a, b| a.audio.cmp(&b.audio));
    let mut all = load(&store);
    // Drop songs that are gone once they are a big part of the file.
    let wanted: HashSet<String> = songs.iter().map(|s| id(s)).collect();
    let keep = |p: &Print| wanted.contains(&p.path) || Path::new(p.path.split('\n').next().unwrap_or("")).exists();
    if all.iter().filter(|p| !keep(p)).count() > all.len() / 5 {
        all.retain(keep);
        let mut bytes = Vec::new();
        all.iter().for_each(|p| encode(p, &mut bytes));
        crate::config::write_atomic(&store, &bytes);
    }
    let mut pairs = known_pairs(dir);
    let done = AtomicUsize::new(0);
    for batch in todo.chunks(BATCH) {
        let next = AtomicUsize::new(0);
        let fresh = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            // Two quiet threads: this can take minutes, and nobody is waiting.
            for _ in 0..2 {
                scope.spawn(|| {
                    in_background();
                    while let Some(song) = batch.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        // Unreadable songs get an empty print, so they aren't tried again.
                        let (secs, items) = listen(&song.audio).unwrap_or_default();
                        fresh.lock().unwrap().push(Print { path: id(song), secs, items });
                        report(done.fetch_add(1, Ordering::Relaxed) + 1, todo.len(), None);
                    }
                });
            }
        });
        let fresh = fresh.into_inner().unwrap();
        let from = all.len();
        let mut bytes = Vec::new();
        fresh.iter().for_each(|p| encode(p, &mut bytes));
        all.extend(fresh);
        pairs.extend(matches(&all, from));
        // Pairs first: if we're interrupted in between, they're just found again.
        if let Ok(json) = serde_json::to_vec(&pairs) {
            crate::config::write_atomic(&dir.join("same-sound.json"), &json);
        }
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&store) {
            let _ = f.write_all(&bytes);
        }
        report(done.load(Ordering::Relaxed), todo.len(), Some(pairs.clone()));
        if stop.load(Ordering::Relaxed) {
            return;
        }
    }
}

/// Identifies one version of one song.
fn id(song: &Song) -> String {
    format!("{}\n{}", song.audio.to_string_lossy(), song.hash)
}

fn listen(path: &Path) -> Option<(f32, Vec<u32>)> {
    let song = crate::audio::decoder(fs::read(path).ok()?).ok()?;
    use rodio::Source;
    let secs = song.total_duration()?.as_secs_f32();
    let (rate, channels) = (song.sample_rate().get(), song.channels().get());
    let mut printer = Fingerprinter::new(&Configuration::preset_test2());
    printer.start(rate, channels as u32).ok()?;
    let mut chunk = Vec::with_capacity(8192 * channels as usize);
    for sample in song.take(rate as usize * channels as usize * LISTEN) {
        chunk.push((sample.clamp(-1.0, 1.0) * 32767.0) as i16);
        if chunk.len() == chunk.capacity() {
            printer.consume(&chunk);
            chunk.clear();
        }
    }
    chunk.truncate(chunk.len() / channels as usize * channels as usize);
    printer.consume(&chunk);
    printer.finish();
    Some((secs, printer.fingerprint().to_vec()))
}

/// Pairs in which at least one song has index `from` or higher.
fn matches(all: &[Print], from: usize) -> Vec<Pair> {
    // Which songs contain each fingerprint item?
    let mut index: Vec<(u32, u32)> = Vec::new();
    let mut unique = Vec::with_capacity(all.len());
    for (i, p) in all.iter().enumerate() {
        let mut items = p.items.clone();
        items.sort_unstable();
        items.dedup();
        unique.push(items.len());
        index.extend(items.into_iter().map(|x| (x, i as u32)));
    }
    index.sort_unstable();
    let mut shared: HashMap<(u32, u32), usize> = HashMap::new();
    for group in index.chunk_by(|a, b| a.0 == b.0) {
        // Items that many songs have, such as silence, say nothing.
        if group.len() > 60 {
            continue;
        }
        for (n, b) in group.iter().enumerate().skip(1).filter(|(_, b)| b.1 as usize >= from) {
            for a in &group[..n] {
                *shared.entry((a.1, b.1)).or_default() += 1;
            }
        }
    }
    let mut found: Vec<(u32, u32)> = shared
        .into_iter()
        .filter(|&((a, b), n)| n >= (unique[a as usize].min(unique[b as usize]) / 50).max(8))
        .map(|(pair, _)| pair)
        .filter(|&(a, b)| same(&all[a as usize], &all[b as usize]))
        .collect();
    found.sort_unstable();
    let path = |i: u32| PathBuf::from(all[i as usize].path.split('\n').next().unwrap_or_default());
    found.into_iter().map(|(a, b)| (path(a), path(b))).collect()
}

fn same(a: &Print, b: &Print) -> bool {
    if a.secs.min(b.secs) < a.secs.max(b.secs) * LENGTH_RATIO {
        return false;
    }
    // Maps have different amounts of silence up front: find the shift most items agree on.
    let mut places: HashMap<u32, Vec<i32>> = HashMap::new();
    for (i, x) in a.items.iter().enumerate() {
        places.entry(*x).or_default().push(i as i32);
    }
    let mut votes: HashMap<i32, u32> = HashMap::new();
    for (k, x) in b.items.iter().enumerate() {
        for i in places.get(x).filter(|p| p.len() <= 4).into_iter().flatten() {
            *votes.entry(i - k as i32).or_default() += 1;
        }
    }
    let Some((&shift, _)) = votes.iter().max_by_key(|(shift, n)| (**n, -shift.abs())) else { return false };
    let start = shift.max(0) as usize;
    let end = a.items.len().min((b.items.len() as i32 + shift).max(0) as usize);
    let shorter = a.items.len().min(b.items.len());
    if end <= start || ((end - start) as f32) < shorter as f32 * LINED_UP {
        return false;
    }
    let other = &b.items[(start as i32 - shift) as usize..];
    let differing: u32 = a.items[start..end].iter().zip(other).map(|(x, y)| (x ^ y).count_ones()).sum();
    (differing as f32) < (end - start) as f32 * 32.0 * MOST_DIFFERENT
}

/// The file is a list of: path length, path, seconds, item count, items.
fn encode(p: &Print, out: &mut Vec<u8>) {
    out.extend((p.path.len() as u32).to_le_bytes());
    out.extend(p.path.as_bytes());
    out.extend(p.secs.to_le_bytes());
    out.extend((p.items.len() as u32).to_le_bytes());
    p.items.iter().for_each(|i| out.extend(i.to_le_bytes()));
}

/// Calls `each` with the path, length and raw items of every complete record.
fn read_store(bytes: &[u8], mut each: impl FnMut(String, f32, &[u8])) {
    fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (head, tail) = rest.split_at_checked(n)?;
        *rest = tail;
        Some(head)
    }
    let mut rest = bytes;
    let mut next = || {
        let len = u32::from_le_bytes(take(&mut rest, 4)?.try_into().ok()?);
        let path = String::from_utf8(take(&mut rest, len as usize)?.to_vec()).ok()?;
        let secs = f32::from_le_bytes(take(&mut rest, 4)?.try_into().ok()?);
        let count = u32::from_le_bytes(take(&mut rest, 4)?.try_into().ok()?);
        Some((path, secs, take(&mut rest, count as usize * 4)?))
    };
    // A half-written end, after a crash, is simply left out.
    while let Some((path, secs, items)) = next() {
        each(path, secs, items);
    }
}

fn store_ids(file: &Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    read_store(&fs::read(file).unwrap_or_default(), |path, _, _| {
        ids.insert(path);
    });
    ids
}

fn load(file: &Path) -> Vec<Print> {
    let mut all = Vec::new();
    let bytes = fs::read(file).unwrap_or_default();
    let mut good = 0;
    read_store(&bytes, |path, secs, items| {
        good += 12 + path.len() + items.len();
        let items = items.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        all.push(Print { path, secs, items });
    });
    // Cut off a damaged end, so what we append stays readable.
    if good < bytes.len() {
        crate::config::write_atomic(file, &bytes[..good]);
    }
    all
}

/// Stay out of the way of games and everything else.
fn in_background() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        // SAFETY: only affects the calling thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: on Linux this lowers just the calling thread.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 15) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn print(name: &str, secs: f32, items: Vec<u32>) -> Print {
        Print { path: name.into(), secs, items }
    }
    /// Repeatable noise.
    fn noise(mut seed: u32, n: usize) -> Vec<u32> {
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed
            })
            .collect()
    }

    #[test]
    fn matches_copies_but_not_others() {
        let song = noise(1, 900);
        // Another encoding: some items differ by a few bits, and it starts later.
        let mut copy = noise(9, 20);
        copy.extend(song.iter().enumerate().map(|(i, x)| if i % 3 == 0 { *x } else { x ^ (1 << (i % 32)) ^ 1 }));
        // A remix shares a third of the song, a medley contains all of it.
        let mut remix = noise(5, 600);
        remix.extend(&song[600..]);
        let mut medley = song.clone();
        medley.extend(noise(7, 50));
        let all = [print("a", 120.0, song), print("b", 122.0, copy), print("c", 120.0, remix), print("d", 500.0, medley), print("e", 120.0, noise(3, 900)), print("f", 1.0, vec![])];
        assert_eq!(matches(&all, 0), [("a".into(), "b".into())]);
        assert_eq!(matches(&all, 1), [("a".into(), "b".into())]);
        assert!(matches(&all, 2).is_empty());
    }

    #[test]
    fn the_store_survives_a_cut_off_end() {
        let file = std::env::temp_dir().join(format!("sabertunes-prints-{}", std::process::id()));
        let mut bytes = Vec::new();
        encode(&print("one", 1.5, vec![1, 2, 3]), &mut bytes);
        let whole = bytes.len();
        encode(&print("two", 2.0, vec![4]), &mut bytes);
        fs::write(&file, &bytes[..bytes.len() - 2]).unwrap();
        let all = load(&file);
        assert_eq!((all.len(), all[0].path.as_str(), all[0].items.as_slice()), (1, "one", &[1, 2, 3][..]));
        assert_eq!(fs::read(&file).unwrap().len(), whole);
        fs::remove_file(&file).unwrap();
    }
}
