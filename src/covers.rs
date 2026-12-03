//! Finds covers online for what has none: albums in the library without
//! embedded or folder art, and the songs internet radio stations play.
//!
//! Albums are looked up on MusicBrainz, with the cover from the Cover Art
//! Archive, falling back to Apple's iTunes search; radio songs ("Artist -
//! Title") on the iTunes search, which also names their album. Lookups run
//! one at a time on a background thread, within the services' rate limits.
//! Found covers are saved in the art cache.

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Album { artist: String, album: String },
    Song { artist: String, title: String },
}

impl Request {
    /// The key a lookup is remembered under (see `library::album_key`).
    pub fn key(&self) -> String {
        match self {
            Request::Album { artist, album } => crate::library::album_key(artist, album),
            Request::Song { artist, title } => song_key(artist, title),
        }
    }
}

pub fn song_key(artist: &str, title: &str) -> String {
    format!("song\u{1f}{}\u{1f}{}", artist.to_lowercase(), title.to_lowercase())
}

/// What a lookup found.
#[derive(Debug)]
pub struct Found {
    pub request: Request,
    pub art: Option<PathBuf>,
    /// The album a radio song is from.
    pub album: Option<String>,
    /// The services couldn't be reached: try again another time.
    pub offline: bool,
}

/// Splits a radio now-playing title ("Artist - Title") in two.
pub fn split_stream_title(t: &str) -> Option<(String, String)> {
    let (artist, title) = t.split_once(" - ")?;
    let (artist, title) = (artist.trim(), title.trim());
    (!artist.is_empty() && !title.is_empty()).then(|| (artist.to_string(), title.to_string()))
}

#[derive(Default)]
struct Queues {
    songs: VecDeque<Request>,
    albums: VecDeque<Request>,
    closed: bool,
}

type Shared = Arc<(Mutex<Queues>, Condvar)>;

pub struct Covers {
    shared: Shared,
}

impl Covers {
    pub fn start(art_dir: PathBuf, done: async_channel::Sender<Found>) -> Covers {
        let shared: Shared = Default::default();
        let s = shared.clone();
        std::thread::Builder::new()
            .name("muzik-covers".into())
            .spawn(move || Worker::new(art_dir).run(&s, &done))
            .expect("spawn covers thread");
        Covers { shared }
    }

    pub fn request(&self, r: Request) {
        let (lock, cv) = &*self.shared;
        let mut q = lock.lock().unwrap();
        match r {
            Request::Song { .. } => {
                // Only what is playing now matters.
                q.songs.clear();
                q.songs.push_back(r);
            }
            Request::Album { .. } => {
                if !q.albums.contains(&r) {
                    q.albums.push_back(r);
                }
            }
        }
        cv.notify_one();
    }
}

impl Drop for Covers {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        lock.lock().unwrap().closed = true;
        cv.notify_one();
    }
}

enum Error {
    /// No answer (offline, timeout, server trouble).
    Offline,
    /// The service answered, but not with what was asked for.
    NotFound,
}

impl From<ureq::Error> for Error {
    fn from(e: ureq::Error) -> Error {
        match e {
            ureq::Error::StatusCode(404) => Error::NotFound,
            e => {
                log::debug!("cover lookup: {e}");
                Error::Offline
            }
        }
    }
}

struct Worker {
    art_dir: PathBuf,
    agent: ureq::Agent,
    last_mb: Option<Instant>,
    last_itunes: Option<Instant>,
}

const MB_GAP: Duration = Duration::from_millis(1100);
const ITUNES_GAP: Duration = Duration::from_millis(3000);

fn wait(last: &mut Option<Instant>, gap: Duration) {
    if let Some(t) = *last {
        let since = t.elapsed();
        if since < gap {
            std::thread::sleep(gap - since);
        }
    }
    *last = Some(Instant::now());
}

impl Worker {
    fn new(art_dir: PathBuf) -> Worker {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(true)
            // MusicBrainz asks clients to say who they are.
            .user_agent(format!(
                "Muzik/{} ( https://github.com/jridder/muzik )",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .into();
        Worker { art_dir, agent, last_mb: None, last_itunes: None }
    }

    fn run(mut self, shared: &Shared, done: &async_channel::Sender<Found>) {
        let _ = std::fs::create_dir_all(&self.art_dir);
        loop {
            let request = {
                let (lock, cv) = &**shared;
                let mut q = lock.lock().unwrap();
                loop {
                    if q.closed {
                        return;
                    }
                    if let Some(r) = q.songs.pop_front().or_else(|| q.albums.pop_front()) {
                        break r;
                    }
                    q = cv.wait(q).unwrap();
                }
            };
            let result = match &request {
                Request::Album { artist, album } => self.album(artist, album),
                Request::Song { artist, title } => self.song(artist, title),
            };
            let found = match result {
                Ok((art, album)) => Found { request, art: Some(art), album, offline: false },
                Err(Error::NotFound) => Found { request, art: None, album: None, offline: false },
                Err(Error::Offline) => {
                    // Leave the remaining albums for another time.
                    shared.0.lock().unwrap().albums.clear();
                    Found { request, art: None, album: None, offline: true }
                }
            };
            log::info!(
                "cover for {:?}: {}",
                found.request,
                match (&found.art, found.offline) {
                    (Some(p), _) => p.display().to_string(),
                    (None, true) => "couldn't look it up".into(),
                    (None, false) => "none found".into(),
                }
            );
            if done.send_blocking(found).is_err() {
                return;
            }
        }
    }

    fn json(&mut self, url: &str, query: &[(&str, &str)]) -> Result<Value, Error> {
        // MusicBrainz turns some requests away (503) even within its rate
        // limit; those are worth another try after a pause.
        for attempt in 0.. {
            let mut req = self.agent.get(url);
            for (k, v) in query {
                req = req.query(*k, *v);
            }
            match req.call() {
                Ok(mut r) => {
                    let text = r.body_mut().with_config().limit(4 << 20).read_to_string()?;
                    return serde_json::from_str(&text).map_err(|_| Error::NotFound);
                }
                Err(ureq::Error::StatusCode(503 | 429)) if attempt < 4 => {
                    std::thread::sleep(Duration::from_secs(2 << attempt));
                }
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!()
    }

    fn album(&mut self, artist: &str, album: &str) -> Result<(PathBuf, Option<String>), Error> {
        match self.musicbrainz(artist, album) {
            Ok(p) => Ok((p, None)),
            Err(Error::NotFound) => {
                wait(&mut self.last_itunes, ITUNES_GAP);
                let term = format!("{artist} {album}");
                let v = self.json(
                    "https://itunes.apple.com/search",
                    &[("term", &term), ("media", "music"), ("entity", "album"), ("limit", "10")],
                )?;
                let url = itunes_album_art(&v, artist, album).ok_or(Error::NotFound)?;
                Ok((self.download(&url, &Request::Album { artist: artist.into(), album: album.into() })?, None))
            }
            Err(e) => Err(e),
        }
    }

    fn musicbrainz(&mut self, artist: &str, album: &str) -> Result<PathBuf, Error> {
        wait(&mut self.last_mb, MB_GAP);
        let query = format!("releasegroup:{} AND artist:{}", lucene_phrase(album), lucene_phrase(artist));
        let v = self.json(
            "https://musicbrainz.org/ws/2/release-group/",
            &[("query", &query), ("fmt", "json"), ("limit", "8")],
        )?;
        let request = Request::Album { artist: artist.into(), album: album.into() };
        // The Cover Art Archive has no cover for many release groups; try
        // the few best matches.
        for id in musicbrainz_matches(&v, artist, album).into_iter().take(3) {
            let url = format!("https://coverartarchive.org/release-group/{id}/front-500");
            match self.download(&url, &request) {
                Err(Error::NotFound) => continue,
                r => return r,
            }
        }
        Err(Error::NotFound)
    }

    fn song(&mut self, artist: &str, title: &str) -> Result<(PathBuf, Option<String>), Error> {
        wait(&mut self.last_itunes, ITUNES_GAP);
        let term = format!("{artist} {title}");
        let v = self.json(
            "https://itunes.apple.com/search",
            &[("term", &term), ("media", "music"), ("entity", "song"), ("limit", "10")],
        )?;
        let (url, album) = itunes_song(&v, artist, title).ok_or(Error::NotFound)?;
        let path = self.download(&url, &Request::Song { artist: artist.into(), title: title.into() })?;
        Ok((path, album))
    }

    /// Fetches an image into the art cache.
    fn download(&mut self, url: &str, request: &Request) -> Result<PathBuf, Error> {
        let data = self.agent.get(url).call()?.body_mut().with_config().limit(16 << 20).read_to_vec()?;
        let ext = match image::guess_format(&data) {
            Ok(image::ImageFormat::Png) => "png",
            Ok(image::ImageFormat::Jpeg) => "jpg",
            Ok(image::ImageFormat::WebP) => "webp",
            _ => return Err(Error::NotFound),
        };
        let path = self.art_dir.join(format!("net-{:016x}.{ext}", hash(&request.key())));
        std::fs::write(&path, data).map_err(|e| {
            log::warn!("couldn't save cover {}: {e}", path.display());
            Error::Offline
        })?;
        Ok(path)
    }
}

fn hash(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn lucene_phrase(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// For comparing names: lower case, letters and digits only, without
/// bracketed extras ("(Remastered)", "[Deluxe Edition]") or a leading "the".
pub fn normalize(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            '&' if depth == 0 => out.push_str("and"),
            c if depth == 0 && c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => {}
        }
    }
    out.strip_prefix("the").filter(|r| !r.is_empty()).map(str::to_string).unwrap_or(out)
}

/// Whether two names are close enough to be the same thing.
pub fn same_name(a: &str, b: &str) -> bool {
    let (a, b) = (normalize(a), normalize(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || (a.len().min(b.len()) >= 5 && (a.starts_with(&b) || b.starts_with(&a)))
}

/// Release-group ids that match, best first.
fn musicbrainz_matches(v: &Value, artist: &str, album: &str) -> Vec<String> {
    let Some(groups) = v["release-groups"].as_array() else { return vec![] };
    let mut out: Vec<(i64, bool, String)> = groups
        .iter()
        .filter_map(|g| {
            let score = g["score"].as_i64().unwrap_or(0);
            let title = g["title"].as_str()?;
            let credit: String = g["artist-credit"]
                .as_array()?
                .iter()
                .map(|c| {
                    format!("{}{}", c["name"].as_str().unwrap_or(""), c["joinphrase"].as_str().unwrap_or(""))
                })
                .collect();
            let various = normalize(artist) == "variousartists";
            if score < 80 || !same_name(title, album) || !(various || same_name(&credit, artist)) {
                return None;
            }
            let is_album = g["primary-type"].as_str() == Some("Album");
            Some((score, is_album, g["id"].as_str()?.to_string()))
        })
        .collect();
    out.sort_by_key(|x| std::cmp::Reverse((x.1, x.0)));
    out.into_iter().map(|(_, _, id)| id).collect()
}

fn itunes_art(r: &Value) -> Option<String> {
    let url = r["artworkUrl100"].as_str()?;
    Some(url.replace("100x100bb", "600x600bb"))
}

fn itunes_album_art(v: &Value, artist: &str, album: &str) -> Option<String> {
    v["results"].as_array()?.iter().find_map(|r| {
        let ok = same_name(r["collectionName"].as_str()?, album)
            && (normalize(artist) == "variousartists" || same_name(r["artistName"].as_str()?, artist));
        if ok { itunes_art(r) } else { None }
    })
}

/// The cover and album of a song.
fn itunes_song(v: &Value, artist: &str, title: &str) -> Option<(String, Option<String>)> {
    let results = v["results"].as_array()?;
    let matches = |r: &&Value| {
        same_name(r["trackName"].as_str().unwrap_or(""), title)
            && same_name(r["artistName"].as_str().unwrap_or(""), artist)
    };
    // Prefer the song's own album over compilations it is also on.
    let r = results
        .iter()
        .filter(matches)
        .find(|r| r["collectionArtistName"].is_null())
        .or_else(|| results.iter().find(matches))?;
    Some((itunes_art(r)?, r["collectionName"].as_str().map(clean_album)))
}

/// iTunes appends " - Single" / " - EP" to album names.
fn clean_album(s: &str) -> String {
    s.strip_suffix(" - Single").or_else(|| s.strip_suffix(" - EP")).unwrap_or(s).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_compare_loosely() {
        assert!(same_name("The Beatles", "Beatles"));
        assert!(same_name("Abbey Road (Remastered 2019)", "Abbey Road"));
        assert!(same_name("Simon & Garfunkel", "Simon and Garfunkel"));
        assert!(same_name("Björk", "björk"));
        assert!(!same_name("Abbey Road", "Let It Be"));
        assert!(!same_name("", ""));
        // Short names must match exactly.
        assert!(!same_name("U2", "U2 Tribute Band"));
        assert!(same_name("Kid A", "Kid A"));
    }

    #[test]
    fn splits_stream_titles() {
        assert_eq!(
            split_stream_title("Boards of Canada - Dayvan Cowboy"),
            Some(("Boards of Canada".into(), "Dayvan Cowboy".into()))
        );
        assert_eq!(
            split_stream_title("Jay-Z - Song - Remix"),
            Some(("Jay-Z".into(), "Song - Remix".into()))
        );
        assert_eq!(split_stream_title("Station ID"), None);
        assert_eq!(split_stream_title(" - Title"), None);
    }

    #[test]
    fn picks_musicbrainz_album() {
        let v = json!({"release-groups": [
            {"id": "single", "score": 100, "title": "Kid A", "primary-type": "Single",
             "artist-credit": [{"name": "Radiohead"}]},
            {"id": "other", "score": 100, "title": "Kid A", "primary-type": "Album",
             "artist-credit": [{"name": "Somebody Else"}]},
            {"id": "album", "score": 95, "title": "Kid A", "primary-type": "Album",
             "artist-credit": [{"name": "Radiohead"}]},
            {"id": "weak", "score": 40, "title": "Kid A", "primary-type": "Album",
             "artist-credit": [{"name": "Radiohead"}]}
        ]});
        assert_eq!(musicbrainz_matches(&v, "Radiohead", "Kid A"), vec!["album", "single"]);
        let v = json!({"release-groups": [
            {"id": "duo", "score": 100, "title": "Bookends", "primary-type": "Album",
             "artist-credit": [{"name": "Simon", "joinphrase": " & "}, {"name": "Garfunkel"}]}
        ]});
        assert_eq!(musicbrainz_matches(&v, "Simon and Garfunkel", "Bookends"), vec!["duo"]);
    }

    #[test]
    fn picks_itunes_song() {
        let v = json!({"results": [
            {"trackName": "Dayvan Cowboy", "artistName": "Boards of Canada",
             "collectionName": "Chill Hits", "collectionArtistName": "Various Artists",
             "artworkUrl100": "https://x/comp/100x100bb.jpg"},
            {"trackName": "Dayvan Cowboy", "artistName": "Boards of Canada",
             "collectionName": "The Campfire Headphase",
             "artworkUrl100": "https://x/own/100x100bb.jpg"}
        ]});
        assert_eq!(
            itunes_song(&v, "Boards of Canada", "Dayvan Cowboy"),
            Some(("https://x/own/600x600bb.jpg".into(), Some("The Campfire Headphase".into())))
        );
        assert_eq!(itunes_song(&v, "Somebody", "Dayvan Cowboy"), None);
        let v = json!({"results": [
            {"collectionName": "Hey - Single", "artistName": "A", "trackName": "Hey",
             "artworkUrl100": "u/100x100bb.jpg"}
        ]});
        assert_eq!(itunes_song(&v, "A", "Hey").unwrap().1.as_deref(), Some("Hey"));
    }
}
