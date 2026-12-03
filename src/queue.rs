//! The play queue: library tracks and streams, played in order, shuffled
//! or repeated.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::engine::{Media, Meta};
use crate::library::{Station, Track};
use crate::radio::{self, IcySource, SharedInfo};

pub enum Source {
    Track(Rc<Track>),
    /// An internet stream; `name` is the bookmark name (or the URL).
    Stream { name: String, url: String },
}

pub struct Item {
    pub source: Source,
    media: RefCell<Option<Media>>,
    /// What the station says about itself (streams Muzik reads itself).
    pub info: SharedInfo,
    /// Leave the stream to libVLC (after Muzik's own reader failed on it).
    direct: Cell<bool>,
}

impl Item {
    fn new(source: Source) -> Rc<Item> {
        Rc::new(Item { source, media: RefCell::default(), info: SharedInfo::default(), direct: Cell::new(false) })
    }

    pub fn track(t: Rc<Track>) -> Rc<Item> {
        Item::new(Source::Track(t))
    }

    pub fn stream(name: &str, url: &str) -> Rc<Item> {
        Item::new(Source::Stream { name: name.into(), url: url.into() })
    }

    pub fn station(s: &Station) -> Rc<Item> {
        Item::stream(&s.name, &s.url)
    }

    /// The libVLC media for this item, made once (so libVLC hands the same
    /// object back in its events).
    pub fn media(&self) -> Option<Media> {
        if self.media.borrow().is_none() {
            let m = match &self.source {
                Source::Track(t) => Media::from_path(&t.path),
                Source::Stream { url, .. } if radio::handles(url) && !self.direct.get() => {
                    Media::from_source(Arc::new(IcySource { url: url.clone(), info: self.info.clone() }))
                }
                Source::Stream { url, .. } => Media::from_location(url),
            }?;
            self.media.replace(Some(m));
        }
        self.media.borrow().clone()
    }

    /// After Muzik's own stream reader failed: let libVLC open the URL.
    /// Returns false if that was already the case.
    pub fn fall_back_to_libvlc(&self) -> bool {
        if !self.is_stream() || self.direct.replace(true) {
            return false;
        }
        self.media.replace(None);
        true
    }

    /// Makes a new libVLC media for this item, for playing it again while
    /// it is still playing (repeat one; libVLC wants a different object).
    fn renew_media(&self) {
        self.media.replace(None);
    }

    fn media_is(&self, m: &Media) -> bool {
        self.media.borrow().as_ref().is_some_and(|x| x.same(m))
    }

    pub fn is_stream(&self) -> bool {
        matches!(self.source, Source::Stream { .. })
    }

    pub fn url(&self) -> Option<&str> {
        match &self.source {
            Source::Stream { url, .. } => Some(url),
            Source::Track(_) => None,
        }
    }

    pub fn title(&self) -> String {
        match &self.source {
            Source::Track(t) => t.title.clone(),
            Source::Stream { name, .. } => {
                // A stream's own name for itself beats a bare URL.
                if name.contains("://") {
                    if let Some(n) = self.info.lock().unwrap().name.clone() {
                        return n;
                    }
                    if let Some(t) = self.media.borrow().as_ref().and_then(|m| m.meta(Meta::Title))
                        && !t.contains("://")
                        && !name.ends_with(&t)
                    {
                        return t;
                    }
                }
                name.clone()
            }
        }
    }

    /// Artist (tracks) or what the station says is playing (streams).
    pub fn subtitle(&self) -> String {
        match &self.source {
            Source::Track(t) => {
                if t.album.is_empty() {
                    t.artist.clone()
                } else if t.artist.is_empty() {
                    t.album.clone()
                } else {
                    format!("{} — {}", t.artist, t.album)
                }
            }
            Source::Stream { url, .. } => {
                let info = self.info.lock().unwrap();
                info.title
                    .clone()
                    .or_else(|| self.media.borrow().as_ref().and_then(|m| m.meta(Meta::NowPlaying)))
                    .or_else(|| info.description.clone())
                    .or_else(|| info.genre.clone())
                    .unwrap_or_else(|| url.clone())
            }
        }
    }

    pub fn duration_us(&self) -> Option<i64> {
        match &self.source {
            Source::Track(t) if t.duration_ms > 0 => Some(t.duration_ms as i64 * 1000),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Repeat {
    #[default]
    Off,
    /// The whole queue, over and over.
    All,
    /// The current item, over and over.
    One,
}

impl Repeat {
    pub fn cycle(self) -> Repeat {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

/// Puts `v` in a random order.
pub fn shuffle<T>(v: &mut [T]) {
    // xorshift seeded from the clock: plenty for shuffling a playlist.
    let mut x = (crate::engine::output::monotonic_us() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

#[derive(Default)]
pub struct Queue {
    pub items: Vec<Rc<Item>>,
    /// The item libVLC is decoding.
    pub decoding: Option<usize>,
    /// The item playback was asked to start with (until libVLC reports it).
    pub pending: Option<usize>,
    /// Media generation → queue index.
    generations: HashMap<u64, usize>,
    pub repeat: Repeat,
    /// While shuffled: the items in the order they were given.
    unshuffled: Option<Vec<Rc<Item>>>,
}

impl Queue {
    /// Replaces the queue; playback starts with `items[start]`. Returns the
    /// index it ended up at (the front, when shuffling).
    pub fn replace(&mut self, items: Vec<Rc<Item>>, start: usize) -> usize {
        self.items = items;
        self.decoding = None;
        self.generations.clear();
        let start = if self.unshuffled.is_some() {
            self.unshuffled = Some(self.items.clone());
            self.shuffle_around(Some(start))
        } else {
            start
        };
        self.pending = Some(start);
        start
    }

    /// Starts again from item `i`, keeping the queue as it is.
    pub fn start_at(&mut self, i: usize) {
        self.decoding = None;
        self.pending = Some(i);
        self.generations.clear();
    }

    pub fn shuffled(&self) -> bool {
        self.unshuffled.is_some()
    }

    /// Turns shuffling on or off. `current` (the item being heard) moves to
    /// the front when shuffling, and keeps its place in the original order
    /// when not; the new index is returned.
    pub fn set_shuffled(&mut self, on: bool, current: Option<usize>) -> Option<usize> {
        if on == self.shuffled() {
            return current;
        }
        let item = current.and_then(|i| self.items.get(i).cloned());
        let old = self.items.clone();
        if on {
            self.unshuffled = Some(old.clone());
            self.shuffle_around(current);
        } else {
            self.items = self.unshuffled.take().unwrap_or_default();
        }
        // Indices kept by the queue follow their items.
        let moved = |i: usize| old.get(i).and_then(|it| self.items.iter().position(|x| Rc::ptr_eq(x, it)));
        self.decoding = self.decoding.and_then(moved);
        self.pending = self.pending.and_then(moved);
        self.generations = self.generations.iter().filter_map(|(&g, &i)| Some((g, moved(i)?))).collect();
        item.and_then(|it| self.items.iter().position(|x| Rc::ptr_eq(x, &it)))
    }

    /// Shuffles the items, putting `first` (if any) at the front.
    fn shuffle_around(&mut self, first: Option<usize>) -> usize {
        let lead = first.filter(|&i| i < self.items.len()).map(|i| self.items.remove(i));
        shuffle(&mut self.items);
        if let Some(l) = lead {
            self.items.insert(0, l);
        }
        0
    }

    /// The item that plays by itself after item `i` ends.
    pub fn following(&self, i: usize) -> Option<usize> {
        let n = self.items.len();
        match self.repeat {
            _ if n == 0 => None,
            Repeat::One => Some(i.min(n - 1)),
            Repeat::All => Some((i + 1) % n),
            Repeat::Off => (i + 1 < n).then_some(i + 1),
        }
    }

    /// Where Next (`by` = 1) or Previous (-1) goes from item `i`: past the
    /// ends only when repeating.
    pub fn step(&self, i: usize, by: isize) -> Option<usize> {
        let n = self.items.len() as isize;
        let j = i as isize + by;
        if n == 0 {
            None
        } else if (0..n).contains(&j) {
            Some(j as usize)
        } else if self.repeat != Repeat::Off {
            Some(j.rem_euclid(n) as usize)
        } else {
            None
        }
    }

    /// The item to queue after the one libVLC is decoding (with a fresh
    /// media if it is the same item again).
    pub fn next_to_decode(&self) -> Option<Rc<Item>> {
        let d = self.decoding?;
        let n = self.following(d)?;
        let item = self.items.get(n)?.clone();
        if n == d {
            item.renew_media();
        }
        Some(item)
    }

    /// libVLC moved on to `media` (generation `generation`). Returns the item
    /// that should now be queued to follow it, if any.
    pub fn decoding(&mut self, generation: u64, media: &Media) -> Option<Rc<Item>> {
        // Search from the expected spot, so a track queued twice resolves
        // to the right occurrence.
        let from = self.decoding.map_or(self.pending.unwrap_or(0), |d| self.following(d).unwrap_or(d + 1));
        let n = self.items.len();
        let idx = (0..n)
            .map(|k| (from + k) % n.max(1))
            .find(|&i| self.items[i].media_is(media))?;
        self.decoding = Some(idx);
        self.generations.insert(generation, idx);
        self.generations.retain(|&g, _| g + 8 > generation);
        self.next_to_decode()
    }

    pub fn index_of_generation(&self, generation: u64) -> Option<usize> {
        self.generations.get(&generation).copied()
    }

    pub fn get(&self, i: usize) -> Option<Rc<Item>> {
        self.items.get(i).cloned()
    }

    pub fn find_media(&self, m: &Media) -> Option<usize> {
        self.items.iter().position(|i| i.media_is(m))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(n: usize) -> Queue {
        let mut q = Queue::default();
        q.replace((0..n).map(|i| Item::stream(&format!("s{i}"), &format!("http://x/{i}"))).collect(), 0);
        q
    }

    fn names(q: &Queue) -> Vec<String> {
        q.items.iter().map(|i| i.title()).collect()
    }

    #[test]
    fn repeat_wraps() {
        let mut q = queue(3);
        assert_eq!(q.following(2), None);
        assert_eq!(q.step(0, -1), None);
        q.repeat = Repeat::All;
        assert_eq!(q.following(2), Some(0));
        assert_eq!(q.step(0, -1), Some(2));
        q.repeat = Repeat::One;
        assert_eq!(q.following(1), Some(1));
        assert_eq!(q.step(1, 1), Some(2));
    }

    #[test]
    fn shuffle_keeps_current_and_restores_order() {
        let mut q = queue(20);
        let before = names(&q);
        q.decoding = Some(7);
        assert_eq!(q.set_shuffled(true, Some(7)), Some(0));
        assert_eq!(q.items[0].title(), "s7");
        assert_eq!(q.decoding, Some(0));
        let mut sorted = names(&q);
        sorted.sort();
        let mut b = before.clone();
        b.sort();
        assert_eq!(sorted, b);
        let at = q.items.iter().position(|i| i.title() == "s3").unwrap();
        assert_eq!(q.set_shuffled(false, Some(at)), Some(3));
        assert_eq!(names(&q), before);
        assert_eq!(q.decoding, Some(7));
    }

    #[test]
    fn replacing_while_shuffled_starts_with_the_chosen_item() {
        let mut q = queue(1);
        q.set_shuffled(true, None);
        let items: Vec<_> = (0..10).map(|i| Item::stream(&format!("t{i}"), "http://y")).collect();
        assert_eq!(q.replace(items, 4), 0);
        assert_eq!(q.items[0].title(), "t4");
        q.set_shuffled(false, Some(0));
        assert_eq!(q.items[4].title(), "t4");
    }
}
