//! Album art: decoded and scaled on a background thread, kept as textures.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

type Key = (PathBuf, i32);

enum Entry {
    Ready(Option<gdk::Texture>),
    /// Being decoded; these images want it when it is ready.
    Loading(Vec<glib::WeakRef<gtk::Image>>),
}

struct Decoded {
    key: Key,
    /// Width, height and RGBA pixels.
    pixels: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Default)]
struct Inner {
    map: RefCell<HashMap<Key, Entry>>,
    /// Which art each image (by address) currently wants: list rows are
    /// recycled, so an image may have moved on before its art is decoded.
    wanted: RefCell<HashMap<usize, Key>>,
}

pub struct ArtCache {
    inner: Rc<Inner>,
    jobs: std::sync::mpsc::Sender<Key>,
}

impl Default for ArtCache {
    fn default() -> Self {
        let inner: Rc<Inner> = Rc::default();
        let (jobs, job_rx) = std::sync::mpsc::channel::<Key>();
        let (done_tx, done_rx) = async_channel::unbounded::<Decoded>();
        std::thread::Builder::new()
            .name("muzik-art".into())
            .spawn(move || {
                while let Ok(key) = job_rx.recv() {
                    let pixels = decode(&key.0, key.1 as u32 * 2);
                    if done_tx.send_blocking(Decoded { key, pixels }).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn art thread");
        let weak = Rc::downgrade(&inner);
        glib::spawn_future_local(async move {
            while let Ok(d) = done_rx.recv().await {
                let Some(inner) = weak.upgrade() else { break };
                inner.finish(d);
            }
        });
        ArtCache { inner, jobs }
    }
}

fn decode(path: &Path, max: u32) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let img = if img.width() > max || img.height() > max {
        img.resize(max, max, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Some((rgba.width(), rgba.height(), rgba.into_raw()))
}

impl Inner {
    fn finish(&self, d: Decoded) {
        let tex = d.pixels.map(|(w, h, px)| {
            gdk::MemoryTexture::new(
                w as i32,
                h as i32,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(px),
                w as usize * 4,
            )
            .upcast::<gdk::Texture>()
        });
        let waiting = match self.map.borrow_mut().insert(d.key.clone(), Entry::Ready(tex.clone())) {
            Some(Entry::Loading(w)) => w,
            _ => vec![],
        };
        let mut wanted = self.wanted.borrow_mut();
        for w in waiting {
            let Some(img) = w.upgrade() else { continue };
            if wanted.get(&addr(&img)) == Some(&d.key) {
                wanted.remove(&addr(&img));
                if let Some(t) = &tex {
                    show_texture(&img, t, d.key.1);
                }
            }
        }
    }
}

impl ArtCache {
    pub fn clear(&self) {
        self.inner.map.borrow_mut().clear();
    }

    /// Shows `art` in `img` as soon as it is decoded (a placeholder until then).
    fn request(&self, img: &gtk::Image, art: &Path, size: i32) {
        let key = (art.to_path_buf(), size);
        let mut map = self.inner.map.borrow_mut();
        let mut wanted = self.inner.wanted.borrow_mut();
        match map.get_mut(&key) {
            Some(Entry::Ready(Some(t))) => {
                wanted.remove(&addr(img));
                show_texture(img, t, size);
            }
            Some(Entry::Ready(None)) => {
                wanted.remove(&addr(img));
            }
            Some(Entry::Loading(w)) => {
                w.push(img.downgrade());
                wanted.insert(addr(img), key);
            }
            None => {
                map.insert(key.clone(), Entry::Loading(vec![img.downgrade()]));
                wanted.insert(addr(img), key.clone());
                let _ = self.jobs.send(key);
            }
        }
    }
}

fn addr(img: &gtk::Image) -> usize {
    img.as_ptr() as usize
}

fn show_texture(img: &gtk::Image, t: &gdk::Texture, size: i32) {
    img.remove_css_class("placeholder");
    img.set_pixel_size(size);
    img.set_paintable(Some(t));
}

/// An image showing `art` (or a placeholder icon) at `size` pixels.
pub fn image(cache: &ArtCache, art: Option<&Path>, size: i32) -> gtk::Image {
    let img = gtk::Image::new();
    set_image(&img, cache, art, size);
    img
}

pub fn set_image(img: &gtk::Image, cache: &ArtCache, art: Option<&Path>, size: i32) {
    img.set_size_request(size, size);
    img.add_css_class("album-art");
    // A smaller note on a tinted square until (or unless) there is art.
    img.add_css_class("placeholder");
    img.set_pixel_size((size * 2 / 5).max(16));
    img.set_icon_name(Some("folder-music-symbolic"));
    match art {
        Some(p) => cache.request(img, p, size),
        None => {
            cache.inner.wanted.borrow_mut().remove(&addr(img));
        }
    }
}
