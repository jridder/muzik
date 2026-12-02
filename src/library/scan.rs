//! Finds audio files in the library folders and reads their tags.
//!
//! Incremental: files whose modification time and size are unchanged since
//! the last scan are skipped. Cover art (embedded, or a cover/folder image
//! next to the files) is copied into the art cache once per album.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use lofty::prelude::*;
use lofty::tag::ItemKey;

use super::Track;

pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "ogg", "oga", "opus", "m4a", "m4b", "mp4", "aac", "wav", "aif", "aiff",
    "wv", "ape", "mpc", "wma", "alac", "dsf", "dff", "mka", "spx",
];

pub struct Scanned {
    pub mtime: i64,
    pub size: i64,
    pub track: Track,
}

#[derive(Default)]
pub struct Changes {
    pub updated: Vec<Scanned>,
    pub removed: Vec<PathBuf>,
}

pub enum Progress {
    /// Files looked at so far, and how many of them need reading.
    Walking { seen: usize, to_read: usize },
    Reading { done: usize, total: usize },
}

fn is_audio(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

fn stamp(meta: &std::fs::Metadata) -> (i64, i64) {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64);
    (mtime, meta.len() as i64)
}

/// Scans `folders`, comparing with what the library knows (`known`).
pub fn scan(
    folders: &[PathBuf],
    known: &HashMap<PathBuf, (i64, i64)>,
    art_dir: &Path,
    mut progress: impl FnMut(Progress),
) -> Changes {
    let mut seen = HashSet::new();
    let mut to_read = Vec::new();
    for folder in folders {
        for entry in walkdir::WalkDir::new(folder).follow_links(true).into_iter().flatten() {
            let path = entry.path();
            if !entry.file_type().is_file() || !is_audio(path) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let st = stamp(&meta);
            seen.insert(path.to_path_buf());
            if known.get(path) != Some(&st) {
                to_read.push((path.to_path_buf(), st));
            }
            if seen.len() % 500 == 0 {
                progress(Progress::Walking { seen: seen.len(), to_read: to_read.len() });
            }
        }
    }
    let removed = known.keys().filter(|p| !seen.contains(*p)).cloned().collect();

    let _ = std::fs::create_dir_all(art_dir);
    let mut art_done: HashMap<u64, Option<PathBuf>> = HashMap::new();
    let total = to_read.len();
    let mut updated = Vec::with_capacity(total);
    for (i, (path, (mtime, size))) in to_read.into_iter().enumerate() {
        if i % 25 == 0 {
            progress(Progress::Reading { done: i, total });
        }
        let track = read_track(&path, art_dir, &mut art_done);
        updated.push(Scanned { mtime, size, track });
    }
    progress(Progress::Reading { done: total, total });
    Changes { updated, removed }
}

fn album_hash(artist: &str, album: &str, dir: &Path) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    artist.to_lowercase().hash(&mut h);
    album.to_lowercase().hash(&mut h);
    // Untitled "albums" are told apart by folder.
    if album.is_empty() {
        dir.hash(&mut h);
    }
    h.finish()
}

/// Reads one file's tags. Files without readable tags still get a track,
/// titled after the file name.
pub fn read_track(path: &Path, art_dir: &Path, art_done: &mut HashMap<u64, Option<PathBuf>>) -> Track {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut t = Track {
        id: 0,
        path: path.to_path_buf(),
        title: stem,
        artist: String::new(),
        album: String::new(),
        album_artist: String::new(),
        genre: String::new(),
        year: None,
        track_no: None,
        disc_no: None,
        duration_ms: 0,
        art: None,
    };
    let mut picture: Option<(Vec<u8>, &'static str)> = None;
    match lofty::read_from_path(path) {
        Ok(file) => {
            t.duration_ms = file.properties().duration().as_millis() as u64;
            if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
                let s = |v: Option<std::borrow::Cow<'_, str>>| v.map(|c| c.trim().to_string()).unwrap_or_default();
                let title = s(tag.title());
                if !title.is_empty() {
                    t.title = title;
                }
                t.artist = s(tag.artist());
                t.album = s(tag.album());
                t.genre = s(tag.genre());
                t.album_artist = tag.get_string(ItemKey::AlbumArtist).unwrap_or("").trim().to_string();
                t.track_no = tag.track();
                t.disc_no = tag.disk();
                t.year = tag.date().map(|d| d.year as i32).filter(|&y| y > 0);
                let pics = tag.pictures();
                if let Some(p) = pics
                    .iter()
                    .find(|p| p.pic_type() == lofty::picture::PictureType::CoverFront)
                    .or_else(|| pics.first())
                {
                    let ext = match p.mime_type() {
                        Some(lofty::picture::MimeType::Png) => "png",
                        _ => "jpg",
                    };
                    picture = Some((p.data().to_vec(), ext));
                }
            }
        }
        Err(e) => log::debug!("no tags in {}: {e}", path.display()),
    }

    let dir = path.parent().unwrap_or(Path::new("/"));
    let key = album_hash(t.album_key_artist(), &t.album, dir);
    t.art = art_done
        .entry(key)
        .or_insert_with(|| {
            let (data, ext) = match picture.take() {
                Some(p) => p,
                None => folder_image(dir)?,
            };
            let dest = art_dir.join(format!("{key:016x}.{ext}"));
            std::fs::write(&dest, data).ok()?;
            Some(dest)
        })
        .clone();
    t
}

fn folder_image(dir: &Path) -> Option<(Vec<u8>, &'static str)> {
    for name in ["cover", "folder", "front", "album", "Cover", "Folder", "Front", "AlbumArt"] {
        for ext in ["jpg", "jpeg", "png", "JPG", "PNG"] {
            let p = dir.join(format!("{name}.{ext}"));
            if let Ok(data) = std::fs::read(&p) {
                let kind = if ext.eq_ignore_ascii_case("png") { "png" } else { "jpg" };
                return Some((data, kind));
            }
        }
    }
    None
}
