//! The play queue: library tracks and streams, played in order.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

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

    pub fn art(&self) -> Option<&std::path::Path> {
        match &self.source {
            Source::Track(t) => t.art.as_deref(),
            Source::Stream { .. } => None,
        }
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
}

impl Queue {
    pub fn replace(&mut self, items: Vec<Rc<Item>>, start: usize) {
        self.items = items;
        self.decoding = None;
        self.pending = Some(start);
        self.generations.clear();
    }

    /// libVLC moved on to `media` (generation `generation`). Returns the item
    /// that should now be queued to follow it, if any.
    pub fn decoding(&mut self, generation: u64, media: &Media) -> Option<Rc<Item>> {
        // Search from the expected spot, so a track queued twice resolves
        // to the right occurrence.
        let from = self.decoding.map_or(self.pending.unwrap_or(0), |d| d + 1);
        let n = self.items.len();
        let idx = (0..n)
            .map(|k| (from + k) % n.max(1))
            .find(|&i| self.items[i].media_is(media))?;
        self.decoding = Some(idx);
        self.generations.insert(generation, idx);
        self.generations.retain(|&g, _| g + 8 > generation);
        self.items.get(idx + 1).cloned()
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
