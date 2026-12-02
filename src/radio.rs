//! Internet radio: Muzik reads http(s) streams itself and hands libVLC the
//! audio, so that it can
//! - ask for and read ICY metadata (station name, now-playing titles), which
//!   libVLC 4's http(s) access doesn't do, and
//! - follow .pls/.m3u playlists to the stream in them (libVLC's player would
//!   only list their entries).
//! HLS (.m3u8) and other schemes are left to libVLC.

use std::io::{self, Read};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What a station says about itself and what it is playing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamInfo {
    /// icy-name.
    pub name: Option<String>,
    pub description: Option<String>,
    pub genre: Option<String>,
    /// Now playing (StreamTitle), usually "Artist - Title".
    pub title: Option<String>,
    /// The URL actually playing, after following playlists.
    pub resolved: Option<String>,
    pub bitrate: Option<u32>,
}

pub type SharedInfo = Arc<Mutex<StreamInfo>>;

/// Whether Muzik should read this URL itself.
pub fn handles(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && !lower.split(['?', '#']).next().unwrap_or("").ends_with(".m3u8")
}

pub struct IcySource {
    pub url: String,
    pub info: SharedInfo,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(15)))
        // A stream that stops sending for this long is gone.
        .timeout_recv_body(Some(Duration::from_secs(20)))
        .http_status_as_error(true)
        .user_agent(format!("Muzik/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn is_playlist(content_type: &str, url: &str) -> bool {
    let ct = content_type.to_ascii_lowercase();
    let path = url.to_ascii_lowercase();
    let path = path.split(['?', '#']).next().unwrap_or("");
    ct.contains("mpegurl")
        || ct.contains("scpls")
        || ct.contains("pls+xml")
        || ct.contains("x-ms-asf")
        || path.ends_with(".pls")
        || path.ends_with(".m3u")
        || path.ends_with(".asx")
}

/// Stream URLs in a .pls, .m3u or .asx playlist, in order.
pub fn playlist_entries(text: &str) -> Vec<String> {
    let mut out = vec![];
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        // .pls: File1=http://…
        let candidate = if let Some((k, v)) = line.split_once('=')
            && k.trim().to_ascii_lowercase().starts_with("file")
        {
            v.trim()
        } else if let Some(at) = line.to_ascii_lowercase().find("href=") {
            // .asx: <ref href="…"/>
            line[at + 5..].split(['"', '\'']).nth(1).unwrap_or("")
        } else {
            line
        };
        if candidate.contains("://") && !candidate.starts_with('#') {
            out.push(candidate.to_string());
        }
    }
    out
}

impl IcySource {
    fn connect(&self) -> Result<(Box<dyn Read + Send>, StreamInfo), String> {
        let agent = agent();
        let mut url = self.url.clone();
        for _ in 0..4 {
            let resp = agent
                .get(&url)
                .header("Icy-MetaData", "1")
                .call()
                .map_err(|e| format!("{url}: {e}"))?;
            let h = resp.headers();
            let get = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string());
            let content_type = get("content-type").unwrap_or_default();
            if is_playlist(&content_type, &url) {
                let mut text = String::new();
                resp.into_body()
                    .into_reader()
                    .take(256 * 1024)
                    .read_to_string(&mut text)
                    .map_err(|e| e.to_string())?;
                url = playlist_entries(&text)
                    .into_iter()
                    .next()
                    .ok_or_else(|| format!("{url}: playlist without streams"))?;
                log::debug!("playlist leads to {url}");
                continue;
            }
            let info = StreamInfo {
                name: get("icy-name").filter(|s| !s.is_empty()),
                description: get("icy-description").filter(|s| !s.is_empty()),
                genre: get("icy-genre").filter(|s| !s.is_empty()),
                title: None,
                resolved: Some(url.clone()),
                bitrate: get("icy-br").and_then(|b| b.split(',').next()?.trim().parse().ok()),
            };
            let metaint = get("icy-metaint").and_then(|m| m.parse::<usize>().ok()).filter(|&m| m > 0);
            let body: Box<dyn Read + Send> = Box::new(resp.into_body().into_reader());
            let reader: Box<dyn Read + Send> = match metaint {
                Some(m) => Box::new(IcyReader::new(body, m, self.info.clone())),
                None => body,
            };
            return Ok((reader, info));
        }
        Err(format!("{}: too many playlists in a row", self.url))
    }
}

impl vlc::InputSource for IcySource {
    fn open(&self) -> Option<(Box<dyn Read + Send>, Option<u64>)> {
        match self.connect() {
            Ok((reader, info)) => {
                log::info!(
                    "stream {}: {}",
                    info.resolved.as_deref().unwrap_or(&self.url),
                    info.name.as_deref().unwrap_or("(no name)")
                );
                *self.info.lock().unwrap() = info;
                Some((reader, None))
            }
            Err(e) => {
                log::warn!("can't open stream: {e}");
                None
            }
        }
    }
}

/// Strips ICY metadata blocks out of a stream, keeping the titles.
pub struct IcyReader<R> {
    inner: R,
    metaint: usize,
    /// Audio bytes until the next metadata block.
    left: usize,
    info: SharedInfo,
}

impl<R: Read> IcyReader<R> {
    pub fn new(inner: R, metaint: usize, info: SharedInfo) -> Self {
        IcyReader { inner, metaint, left: metaint, info }
    }

    fn read_metadata(&mut self) -> io::Result<()> {
        let mut len = [0u8; 1];
        self.inner.read_exact(&mut len)?;
        let n = len[0] as usize * 16;
        if n > 0 {
            let mut block = vec![0u8; n];
            self.inner.read_exact(&mut block)?;
            let text = String::from_utf8_lossy(&block);
            if let Some(t) = stream_title(&text) {
                let mut info = self.info.lock().unwrap();
                if info.title.as_deref() != Some(t.as_str()) {
                    log::debug!("now playing: {t}");
                    info.title = (!t.is_empty()).then_some(t);
                }
            }
        }
        self.left = self.metaint;
        Ok(())
    }
}

impl<R: Read> Read for IcyReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            self.read_metadata()?;
        }
        let want = buf.len().min(self.left);
        let n = self.inner.read(&mut buf[..want])?;
        self.left -= n;
        Ok(n)
    }
}

/// The StreamTitle in an ICY metadata block (`StreamTitle='…';StreamUrl='…';`).
pub fn stream_title(meta: &str) -> Option<String> {
    let start = meta.find("StreamTitle='")? + "StreamTitle='".len();
    let rest = &meta[start..];
    // Titles may contain apostrophes; the value ends at "';".
    let end = rest.find("';").or_else(|| rest.rfind('\''))?;
    Some(rest[..end].trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stream_titles() {
        assert_eq!(
            stream_title("StreamTitle='Boards of Canada - Dayvan Cowboy';StreamUrl='';\0\0").as_deref(),
            Some("Boards of Canada - Dayvan Cowboy")
        );
        assert_eq!(stream_title("StreamTitle='Don't Stop';").as_deref(), Some("Don't Stop"));
        assert_eq!(stream_title("StreamTitle='';").as_deref(), Some(""));
        assert_eq!(stream_title("nothing here"), None);
    }

    #[test]
    fn strips_metadata_blocks() {
        // metaint 4: AAAA [1 block of 16: title] BBBB [0] CC
        let mut data = b"AAAA".to_vec();
        let meta = b"StreamTitle='X';";
        data.push(1);
        data.extend_from_slice(meta);
        data.extend_from_slice(b"BBBB");
        data.push(0);
        data.extend_from_slice(b"CC");
        let info = SharedInfo::default();
        let mut r = IcyReader::new(&data[..], 4, info.clone());
        let mut out = vec![];
        r.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"AAAABBBBCC");
        assert_eq!(info.lock().unwrap().title.as_deref(), Some("X"));
    }

    #[test]
    fn reads_playlists() {
        let pls = "[playlist]\nNumberOfEntries=2\nFile1=http://a.example/stream\nTitle1=A\nFile2=http://b.example/\n";
        assert_eq!(playlist_entries(pls), ["http://a.example/stream", "http://b.example/"]);
        let m3u = "#EXTM3U\n#EXTINF:-1,Station\nhttps://c.example/live.mp3\n";
        assert_eq!(playlist_entries(m3u), ["https://c.example/live.mp3"]);
        let asx = "<asx version=\"3.0\"><entry><ref href=\"http://d.example/s\"/></entry></asx>";
        assert_eq!(playlist_entries(asx), ["http://d.example/s"]);
        assert!(is_playlist("audio/x-scpls", "http://x/"));
        assert!(is_playlist("text/plain", "http://x/listen.pls?x=1"));
        assert!(!is_playlist("audio/mpeg", "http://x/stream"));
        assert!(handles("https://x/stream"));
        assert!(!handles("https://x/live/index.m3u8"));
        assert!(!handles("rtsp://x/stream"));
    }
}
