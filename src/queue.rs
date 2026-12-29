//! What plays next. No audio in here, so it can be tested on its own.

use crate::config::Repeat;
use crate::library::Song;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Queue {
    /// Songs in the order the list shows them.
    order: Vec<Arc<Song>>,
    /// The order they are played in: same as `order`, or shuffled.
    play: Vec<Arc<Song>>,
    cursor: Option<usize>,
    /// The next shuffled round, once somebody has asked what comes next.
    next_round: Option<Vec<Arc<Song>>>,
    pub shuffle: bool,
    pub repeat: Repeat,
    rng: u64,
}

impl Queue {
    pub fn new(shuffle: bool, repeat: Repeat) -> Self {
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        Self { order: vec![], play: vec![], cursor: None, next_round: None, shuffle, repeat, rng: seed | 1 }
    }

    pub fn current(&self) -> Option<&Arc<Song>> {
        self.play.get(self.cursor?)
    }

    /// The library or its sorting changed: keep the current song and, when
    /// shuffled, the history and what's still to come.
    pub fn set_order(&mut self, order: Vec<Arc<Song>>) {
        let current = self.current().cloned();
        self.order = order;
        self.next_round = None;
        if self.shuffle && !self.play.is_empty() {
            // Songs may have been merged or split since: match them by any of their maps.
            let mut places: HashMap<&PathBuf, usize> = HashMap::new();
            for (i, s) in self.order.iter().enumerate() {
                places.extend(s.copies.iter().chain([&s.audio]).map(|p| (p, i)));
            }
            let mut used = HashSet::new();
            self.play = self
                .play
                .iter()
                .filter_map(|s| s.copies.iter().chain([&s.audio]).find_map(|p| places.get(p)))
                .filter(|i| used.insert(**i))
                .map(|i| self.order[*i].clone())
                .collect();
            self.locate(current);
            let first = self.cursor.map_or(0, |c| c + 1);
            let new: Vec<_> = (0..self.order.len()).filter(|i| !used.contains(i)).map(|i| self.order[i].clone()).collect();
            if !new.is_empty() {
                self.play.extend(new);
                self.shuffle_from(first);
            }
        } else {
            self.rebuild(current);
        }
    }

    pub fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
        self.next_round = None;
        let current = self.current().cloned();
        self.rebuild(current);
    }

    /// Point at a specific song (the user picked it).
    pub fn select(&mut self, song: &Arc<Song>) -> bool {
        let Some(found) = self.play.iter().position(|s| s.is(song)) else { return false };
        match self.cursor {
            // Move it to be next in the shuffle, so "previous" still goes back.
            Some(c) if self.shuffle && found != c => {
                let s = self.play.remove(found);
                let at = if found < c { c } else { c + 1 };
                self.play.insert(at, s);
                self.cursor = Some(at);
            }
            None if self.shuffle => {
                self.play.swap(0, found);
                self.cursor = Some(0);
            }
            _ => self.cursor = Some(found),
        }
        true
    }

    /// Step forward. `None` when the end is reached and nothing repeats.
    pub fn next(&mut self) -> Option<Arc<Song>> {
        if self.play.is_empty() {
            return None;
        }
        let next = self.cursor.map_or(0, |c| c + 1);
        if next < self.play.len() {
            self.cursor = Some(next);
        } else if self.repeat == Repeat::Off {
            return None;
        } else {
            if self.shuffle {
                self.play = self.next_round.take().unwrap_or_else(|| self.new_round());
            }
            self.cursor = Some(0);
        }
        self.current().cloned()
    }

    /// What `next` would return, without going there.
    pub fn upcoming(&mut self) -> Option<Arc<Song>> {
        let next = self.cursor.map_or(0, |c| c + 1);
        if next < self.play.len() {
            return Some(self.play[next].clone());
        }
        if self.repeat == Repeat::Off || self.play.is_empty() {
            return None;
        }
        if !self.shuffle {
            return Some(self.play[0].clone());
        }
        if self.next_round.is_none() {
            self.next_round = Some(self.new_round());
        }
        self.next_round.as_ref().map(|r| r[0].clone())
    }

    fn new_round(&mut self) -> Vec<Arc<Song>> {
        let last = self.current().cloned();
        let before = self.play.clone();
        self.shuffle_from(0);
        let mut round = std::mem::replace(&mut self.play, before);
        // Don't start the new round with the song that just ended.
        if round.len() > 1 && last.is_some_and(|l| l.is(&round[0])) {
            let end = round.len() - 1;
            round.swap(0, end);
        }
        round
    }

    pub fn previous(&mut self) -> Option<Arc<Song>> {
        if self.play.is_empty() {
            return None;
        }
        self.cursor = Some(match self.cursor {
            Some(0) | None if self.repeat != Repeat::Off && !self.shuffle => self.play.len() - 1,
            Some(0) | None => 0,
            Some(c) => c - 1,
        });
        self.current().cloned()
    }

    fn rebuild(&mut self, current: Option<Arc<Song>>) {
        self.play = self.order.clone();
        self.locate(current);
        if self.shuffle {
            if let Some(c) = self.cursor {
                self.play.swap(0, c);
                self.cursor = Some(0);
                self.shuffle_from(1);
            } else {
                self.shuffle_from(0);
            }
        }
    }

    fn locate(&mut self, current: Option<Arc<Song>>) {
        self.cursor = current.and_then(|c| {
            // The very same map if it's there, else whatever it was merged into.
            let same = self.play.iter().position(|s| s.audio == c.audio);
            same.or_else(|| self.play.iter().position(|s| s.is(&c)))
        });
    }

    fn shuffle_from(&mut self, start: usize) {
        for i in (start + 1..self.play.len()).rev() {
            // xorshift64*
            self.rng ^= self.rng >> 12;
            self.rng ^= self.rng << 25;
            self.rng ^= self.rng >> 27;
            let r = self.rng.wrapping_mul(0x2545F4914F6CDD1D) >> 32;
            let j = start + (r as usize) % (i - start + 1);
            self.play.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn songs(n: usize) -> Vec<Arc<Song>> {
        (0..n).map(|i| Arc::new(Song { audio: format!("{i}").into(), title: format!("{i}"), ..Default::default() })).collect()
    }
    fn t(s: Option<Arc<Song>>) -> String {
        s.map_or("-".into(), |s| s.title.clone())
    }

    #[test]
    fn in_order() {
        let mut q = Queue::new(false, Repeat::Off);
        let l = songs(3);
        q.set_order(l.clone());
        assert_eq!([t(q.next()), t(q.next()), t(q.next()), t(q.next())], ["0", "1", "2", "-"]);
        q.repeat = Repeat::All;
        assert_eq!([t(q.next()), t(q.previous()), t(q.previous())], ["0", "2", "1"]);
        q.set_order(l.iter().rev().cloned().collect());
        assert_eq!(t(q.next()), "0");
    }

    #[test]
    fn shuffle_plays_everything_once_and_goes_back() {
        let mut q = Queue::new(true, Repeat::All);
        let l = songs(50);
        q.set_order(l.clone());
        let mut round: Vec<_> = (0..50).map(|_| t(q.next())).collect();
        let mut once = round.clone();
        once.sort();
        once.dedup();
        assert_eq!(once.len(), 50);
        for _ in 0..120 {
            let promised = t(q.upcoming());
            assert_eq!(promised, t(q.next()));
        }
        while q.cursor != Some(49) {
            q.next();
        }
        round[49] = t(q.current().cloned());
        let last = round[49].clone();
        assert_ne!(t(q.next()), last);
        let here = t(q.next());
        assert!(q.select(&l[7]) && t(q.current().cloned()) == "7");
        if here != "7" {
            assert_eq!(t(q.previous()), here);
        }
        // New songs never disturb the past, and all of them get played.
        q.set_order(songs(60));
        assert_eq!(q.play.len(), 60);
        assert_eq!(t(q.current().cloned()), here);
        q.set_shuffle(false);
        assert_eq!(t(q.current().cloned()), here);
    }

    #[test]
    fn merging_keeps_the_place() {
        for shuffle in [false, true] {
            let mut q = Queue::new(shuffle, Repeat::All);
            let l = songs(30);
            q.set_order(l.clone());
            for _ in 0..10 {
                q.next();
            }
            let here = q.current().cloned().unwrap();
            // Every song gets merged with the one before it.
            let pairs: Vec<Arc<Song>> = l.chunks(2).map(|c| Arc::new(Song { copies: c.iter().map(|s| s.audio.clone()).collect(), ..Song::clone(&c[0]) })).collect();
            q.set_order(pairs);
            assert_eq!(q.play.len(), 15);
            assert!(q.current().unwrap().is(&here));
            q.set_order(l);
            assert_eq!(q.play.len(), 30);
        }
    }

    #[test]
    fn empty() {
        let mut q = Queue::new(true, Repeat::All);
        assert!(q.next().is_none() && q.previous().is_none());
    }
}
