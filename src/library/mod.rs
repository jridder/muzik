//! The music library (tracks found in the user's folders) and stream
//! bookmarks, kept in an SQLite database.

pub mod scan;

use std::path::{Path, PathBuf};
use std::rc::Rc;

use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: Option<i32>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub duration_ms: u64,
    /// Cover image in the art cache, if the file has one.
    pub art: Option<PathBuf>,
}

impl Track {
    /// The artist an album is filed under.
    pub fn album_key_artist(&self) -> &str {
        if self.album_artist.is_empty() { &self.artist } else { &self.album_artist }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Album {
    pub title: String,
    pub artist: String,
    pub year: Option<i32>,
    /// From the files, or found online later (hence changeable).
    pub art: std::cell::RefCell<Option<PathBuf>>,
    pub tracks: Vec<Rc<Track>>,
}

impl Album {
    pub fn key(&self) -> String {
        album_key(&self.artist, &self.title)
    }

    pub fn art(&self) -> Option<PathBuf> {
        self.art.borrow().clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    /// Paths and URLs in order (see `Entry`).
    pub entries: Vec<Entry>,
}

/// One song or stream in a playlist. Songs are kept by path, so a
/// playlist survives rescans (and shows songs that are gone as missing).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Entry {
    Track(PathBuf),
    Stream { name: String, url: String },
}

/// How an album is known in the covers table.
pub fn album_key(artist: &str, album: &str) -> String {
    format!("album\u{1f}{}\u{1f}{}", artist.to_lowercase(), album.to_lowercase())
}

/// The result of an online cover lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cover {
    pub art: Option<PathBuf>,
    /// The album a radio song is from.
    pub album: Option<String>,
    /// Unix time of the lookup.
    pub checked: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Station {
    pub id: i64,
    pub name: String,
    pub url: String,
}

pub struct Library {
    db: Connection,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tracks (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    mtime INTEGER NOT NULL,
    size INTEGER NOT NULL,
    title TEXT NOT NULL,
    artist TEXT NOT NULL,
    album TEXT NOT NULL,
    album_artist TEXT NOT NULL,
    genre TEXT NOT NULL,
    year INTEGER,
    track_no INTEGER,
    disc_no INTEGER,
    duration_ms INTEGER NOT NULL,
    art TEXT
);
CREATE TABLE IF NOT EXISTS stations (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    position INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS playlists (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    created INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS playlist_entries (
    playlist INTEGER NOT NULL,
    position INTEGER NOT NULL,
    path TEXT,
    url TEXT,
    name TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (playlist, position)
);
CREATE TABLE IF NOT EXISTS covers (
    key TEXT PRIMARY KEY,
    art TEXT,
    album TEXT,
    checked INTEGER NOT NULL
);
";

impl Library {
    pub fn open(path: &Path) -> rusqlite::Result<Library> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Library { db })
    }

    #[cfg(test)]
    pub fn in_memory() -> Library {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        Library { db }
    }

    /// All tracks, ordered by album artist, album, disc and track.
    pub fn tracks(&self) -> Vec<Rc<Track>> {
        let mut st = self
            .db
            .prepare(
                "SELECT id, path, title, artist, album, album_artist, genre, year, track_no,
                        disc_no, duration_ms, art
                 FROM tracks
                 ORDER BY lower(CASE album_artist WHEN '' THEN artist ELSE album_artist END),
                          lower(album), disc_no, track_no, lower(title)",
            )
            .unwrap();
        st.query_map([], |r| {
            Ok(Rc::new(Track {
                id: r.get(0)?,
                path: PathBuf::from(r.get::<_, String>(1)?),
                title: r.get(2)?,
                artist: r.get(3)?,
                album: r.get(4)?,
                album_artist: r.get(5)?,
                genre: r.get(6)?,
                year: r.get(7)?,
                track_no: r.get(8)?,
                disc_no: r.get(9)?,
                duration_ms: r.get::<_, i64>(10)? as u64,
                art: r.get::<_, Option<String>>(11)?.map(PathBuf::from),
            }))
        })
        .unwrap()
        .filter_map(Result::ok)
        .collect()
    }

    /// (mtime, size) of every known file, for incremental scans.
    pub fn file_stamps(&self) -> std::collections::HashMap<PathBuf, (i64, i64)> {
        let mut st = self.db.prepare("SELECT path, mtime, size FROM tracks").unwrap();
        st.query_map([], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), (r.get(1)?, r.get(2)?))))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    pub fn apply(&mut self, changes: &scan::Changes) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        {
            let mut del = tx.prepare("DELETE FROM tracks WHERE path = ?1")?;
            for p in &changes.removed {
                del.execute([p.to_string_lossy()])?;
            }
            let mut up = tx.prepare(
                "INSERT INTO tracks (path, mtime, size, title, artist, album, album_artist, genre,
                                     year, track_no, disc_no, duration_ms, art)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(path) DO UPDATE SET
                    mtime = excluded.mtime, size = excluded.size, title = excluded.title,
                    artist = excluded.artist, album = excluded.album,
                    album_artist = excluded.album_artist, genre = excluded.genre,
                    year = excluded.year, track_no = excluded.track_no,
                    disc_no = excluded.disc_no, duration_ms = excluded.duration_ms,
                    art = excluded.art",
            )?;
            for s in &changes.updated {
                let t = &s.track;
                up.execute(params![
                    t.path.to_string_lossy(),
                    s.mtime,
                    s.size,
                    t.title,
                    t.artist,
                    t.album,
                    t.album_artist,
                    t.genre,
                    t.year,
                    t.track_no,
                    t.disc_no,
                    t.duration_ms as i64,
                    t.art.as_ref().map(|p| p.to_string_lossy().into_owned()),
                ])?;
            }
        }
        tx.commit()
    }

    /// Online cover lookups done so far, by key.
    pub fn covers(&self) -> std::collections::HashMap<String, Cover> {
        let mut st = self.db.prepare("SELECT key, art, album, checked FROM covers").unwrap();
        st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Cover {
                    art: r.get::<_, Option<String>>(1)?.map(PathBuf::from),
                    album: r.get(2)?,
                    checked: r.get(3)?,
                },
            ))
        })
        .unwrap()
        .filter_map(Result::ok)
        .collect()
    }

    pub fn set_cover(&self, key: &str, c: &Cover) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO covers (key, art, album, checked) VALUES (?1, ?2, ?3, ?4)",
            params![key, c.art.as_ref().map(|p| p.to_string_lossy().into_owned()), c.album, c.checked],
        )?;
        Ok(())
    }

    /// All playlists, A to Z, with their entries.
    pub fn playlists(&self) -> Vec<Playlist> {
        let mut st = self.db.prepare("SELECT id, name FROM playlists ORDER BY lower(name), id").unwrap();
        let lists: Vec<(i64, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        lists
            .into_iter()
            .map(|(id, name)| Playlist { id, name, entries: self.entries(id) })
            .collect()
    }

    pub fn playlist(&self, id: i64) -> Option<Playlist> {
        let name: String = self
            .db
            .query_row("SELECT name FROM playlists WHERE id = ?1", [id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()?;
        Some(Playlist { id, name, entries: self.entries(id) })
    }

    fn entries(&self, id: i64) -> Vec<Entry> {
        let mut st = self
            .db
            .prepare("SELECT path, url, name FROM playlist_entries WHERE playlist = ?1 ORDER BY position")
            .unwrap();
        st.query_map([id], |r| {
            let (path, url, name): (Option<String>, Option<String>, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            Ok(match (path, url) {
                (Some(p), _) => Some(Entry::Track(PathBuf::from(p))),
                (None, Some(url)) => Some(Entry::Stream { name, url }),
                _ => None,
            })
        })
        .unwrap()
        .filter_map(|r| r.ok().flatten())
        .collect()
    }

    pub fn create_playlist(&self, name: &str, entries: &[Entry]) -> rusqlite::Result<i64> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        self.db.execute("INSERT INTO playlists (name, created) VALUES (?1, ?2)", params![name, now])?;
        let id = self.db.last_insert_rowid();
        self.set_entries(id, entries)?;
        Ok(id)
    }

    pub fn rename_playlist(&self, id: i64, name: &str) -> rusqlite::Result<()> {
        self.db.execute("UPDATE playlists SET name = ?2 WHERE id = ?1", params![id, name])?;
        Ok(())
    }

    pub fn delete_playlist(&self, id: i64) -> rusqlite::Result<()> {
        self.db.execute("DELETE FROM playlist_entries WHERE playlist = ?1", [id])?;
        self.db.execute("DELETE FROM playlists WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Replaces a playlist's entries (after adding, removing or moving).
    pub fn set_entries(&self, id: i64, entries: &[Entry]) -> rusqlite::Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM playlist_entries WHERE playlist = ?1", [id])?;
        {
            let mut ins = tx.prepare(
                "INSERT INTO playlist_entries (playlist, position, path, url, name) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (i, e) in entries.iter().enumerate() {
                match e {
                    Entry::Track(p) => ins.execute(params![id, i as i64, p.to_string_lossy(), None::<String>, ""])?,
                    Entry::Stream { name, url } => ins.execute(params![id, i as i64, None::<String>, url, name])?,
                };
            }
        }
        tx.commit()
    }

    pub fn stations(&self) -> Vec<Station> {
        let mut st = self
            .db
            .prepare("SELECT id, name, url FROM stations ORDER BY position, lower(name)")
            .unwrap();
        st.query_map([], |r| Ok(Station { id: r.get(0)?, name: r.get(1)?, url: r.get(2)? }))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    pub fn station_by_url(&self, url: &str) -> Option<Station> {
        self.db
            .query_row("SELECT id, name, url FROM stations WHERE url = ?1", [url], |r| {
                Ok(Station { id: r.get(0)?, name: r.get(1)?, url: r.get(2)? })
            })
            .optional()
            .ok()
            .flatten()
    }

    pub fn add_station(&self, name: &str, url: &str) -> rusqlite::Result<Station> {
        let pos: i64 = self
            .db
            .query_row("SELECT coalesce(max(position), 0) + 1 FROM stations", [], |r| r.get(0))?;
        self.db.execute(
            "INSERT INTO stations (name, url, position) VALUES (?1, ?2, ?3)",
            params![name, url, pos],
        )?;
        Ok(Station { id: self.db.last_insert_rowid(), name: name.into(), url: url.into() })
    }

    pub fn update_station(&self, s: &Station) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE stations SET name = ?2, url = ?3 WHERE id = ?1",
            params![s.id, s.name, s.url],
        )?;
        Ok(())
    }

    pub fn remove_station(&self, id: i64) -> rusqlite::Result<()> {
        self.db.execute("DELETE FROM stations WHERE id = ?1", [id])?;
        Ok(())
    }
}

/// Groups tracks (already in album order) into albums.
pub fn albums(tracks: &[Rc<Track>]) -> Vec<Album> {
    let mut out: Vec<Album> = Vec::new();
    for t in tracks {
        let artist = t.album_key_artist();
        match out.last_mut() {
            Some(a) if a.title == t.album && a.artist == artist => {
                a.year = a.year.or(t.year);
                if a.art.borrow().is_none() {
                    a.art.replace(t.art.clone());
                }
                a.tracks.push(t.clone());
            }
            _ => out.push(Album {
                title: t.album.clone(),
                artist: artist.to_string(),
                year: t.year,
                art: t.art.clone().into(),
                tracks: vec![t.clone()],
            }),
        }
    }
    out
}

/// Album artists, A to Z, with their albums.
pub fn artists(albums: &[Album]) -> Vec<(String, Vec<usize>)> {
    let mut map: std::collections::BTreeMap<String, (String, Vec<usize>)> = Default::default();
    for (i, a) in albums.iter().enumerate() {
        map.entry(a.artist.to_lowercase())
            .or_insert_with(|| (a.artist.clone(), vec![]))
            .1
            .push(i);
    }
    map.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(path: &str, artist: &str, album: &str, n: u32) -> scan::Scanned {
        scan::Scanned {
            mtime: 1,
            size: 2,
            track: Track {
                id: 0,
                path: path.into(),
                title: format!("Song {n}"),
                artist: artist.into(),
                album: album.into(),
                album_artist: String::new(),
                genre: String::new(),
                year: Some(2001),
                track_no: Some(n),
                disc_no: None,
                duration_ms: 1000,
                art: None,
            },
        }
    }

    #[test]
    fn stores_and_groups_tracks() {
        let mut lib = Library::in_memory();
        let changes = scan::Changes {
            updated: vec![
                track("/m/b2.flac", "Beta", "Second", 2),
                track("/m/a1.flac", "alpha", "First", 1),
                track("/m/b1.flac", "Beta", "Second", 1),
            ],
            removed: vec![],
        };
        lib.apply(&changes).unwrap();
        let t = lib.tracks();
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].artist, "alpha");
        assert_eq!(t[1].title, "Song 1");
        let al = albums(&t);
        assert_eq!(al.len(), 2);
        assert_eq!(al[1].tracks.len(), 2);
        assert_eq!(artists(&al).len(), 2);
        lib.apply(&scan::Changes { updated: vec![], removed: vec!["/m/a1.flac".into()] })
            .unwrap();
        assert_eq!(lib.tracks().len(), 2);
        assert_eq!(lib.file_stamps().len(), 2);
    }

    #[test]
    fn stations_round_trip() {
        let lib = Library::in_memory();
        let s = lib.add_station("Radio", "http://example.invalid/stream").unwrap();
        lib.add_station("Another", "http://example.invalid/2").unwrap();
        assert_eq!(lib.stations()[0].name, "Radio");
        lib.update_station(&Station { name: "Renamed".into(), ..s.clone() }).unwrap();
        assert_eq!(lib.station_by_url(&s.url).unwrap().name, "Renamed");
        lib.remove_station(s.id).unwrap();
        assert_eq!(lib.stations().len(), 1);
    }

    #[test]
    fn playlists_round_trip() {
        let lib = Library::in_memory();
        let a = Entry::Track("/m/a.flac".into());
        let b = Entry::Stream { name: "Radio".into(), url: "http://example.invalid/s".into() };
        let id = lib.create_playlist("Mix", &[a.clone(), b.clone()]).unwrap();
        lib.create_playlist("another", &[]).unwrap();
        let all = lib.playlists();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "another");
        assert_eq!(lib.playlist(id).unwrap().entries, vec![a.clone(), b.clone()]);
        lib.set_entries(id, &[b.clone(), a.clone(), a.clone()]).unwrap();
        assert_eq!(lib.playlist(id).unwrap().entries, vec![b, a.clone(), a]);
        lib.rename_playlist(id, "Renamed").unwrap();
        assert_eq!(lib.playlist(id).unwrap().name, "Renamed");
        lib.delete_playlist(id).unwrap();
        assert!(lib.playlist(id).is_none());
        assert_eq!(lib.playlists().len(), 1);
    }

    #[test]
    fn covers_round_trip() {
        let lib = Library::in_memory();
        let key = album_key("Radiohead", "Kid A");
        assert_eq!(key, album_key("radiohead", "KID A"));
        let c = Cover { art: Some("/a/b.jpg".into()), album: None, checked: 5 };
        lib.set_cover(&key, &c).unwrap();
        lib.set_cover("miss", &Cover { art: None, album: None, checked: 6 }).unwrap();
        let all = lib.covers();
        assert_eq!(all[&key], c);
        assert_eq!(all["miss"].art, None);
    }
}
