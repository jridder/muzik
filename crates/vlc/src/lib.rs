//! A small safe wrapper over the parts of libVLC 4 that Muzik uses.
//!
//! libVLC calls back from its own threads, often while holding the player's
//! lock, so event and audio handlers must never call back into the player.
//! Forward events to another thread (Muzik sends them to the GTK main loop).

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::path::Path;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use vlc_sys as sys;

/// Version string of the loaded libVLC, e.g. "4.0.0-dev Otto Chriek".
pub fn version() -> String {
    unsafe { cstr(sys::libvlc_get_version()) }.unwrap_or_default()
}

unsafe fn cstr(p: *const c_char) -> Option<String> {
    if p.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }
}

/// Takes a string libVLC allocated, and frees it.
unsafe fn take_cstr(p: *mut c_char) -> Option<String> {
    let s = unsafe { cstr(p) };
    if !p.is_null() {
        unsafe { sys::libvlc_free(p.cast()) };
    }
    s
}

// ----- Instance -------------------------------------------------------------

pub struct Instance(NonNull<sys::libvlc_instance_t>);

unsafe impl Send for Instance {}
unsafe impl Sync for Instance {}

impl Instance {
    /// Creates a libVLC instance with the given command-line style options.
    pub fn new(args: &[&str]) -> Option<Instance> {
        let owned: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap()).collect();
        let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        let p = unsafe { sys::libvlc_new(ptrs.len() as c_int, ptrs.as_ptr()) };
        NonNull::new(p).map(Instance)
    }

    /// Tells libVLC how to name the app to the sound server and in HTTP requests.
    pub fn set_user_agent(&self, name: &str, http: &str) {
        let n = CString::new(name).unwrap();
        let h = CString::new(http).unwrap();
        unsafe { sys::libvlc_set_user_agent(self.0.as_ptr(), n.as_ptr(), h.as_ptr()) }
    }

    /// Sets the application id, version and icon name used by output modules.
    pub fn set_app_id(&self, id: &str, version: &str, icon: &str) {
        let i = CString::new(id).unwrap();
        let v = CString::new(version).unwrap();
        let ic = CString::new(icon).unwrap();
        unsafe { sys::libvlc_set_app_id(self.0.as_ptr(), i.as_ptr(), v.as_ptr(), ic.as_ptr()) }
    }

    pub fn last_error() -> Option<String> {
        unsafe { cstr(sys::libvlc_errmsg()) }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { sys::libvlc_release(self.0.as_ptr()) }
    }
}

// ----- Media ----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Meta {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Genre,
    TrackNumber,
    DiscNumber,
    Date,
    NowPlaying,
    ArtworkUrl,
    Url,
    Description,
    Publisher,
}

impl Meta {
    fn raw(self) -> sys::libvlc_meta_t {
        use sys::libvlc_meta_t as M;
        match self {
            Meta::Title => M::libvlc_meta_Title,
            Meta::Artist => M::libvlc_meta_Artist,
            Meta::Album => M::libvlc_meta_Album,
            Meta::AlbumArtist => M::libvlc_meta_AlbumArtist,
            Meta::Genre => M::libvlc_meta_Genre,
            Meta::TrackNumber => M::libvlc_meta_TrackNumber,
            Meta::DiscNumber => M::libvlc_meta_DiscNumber,
            Meta::Date => M::libvlc_meta_Date,
            Meta::NowPlaying => M::libvlc_meta_NowPlaying,
            Meta::ArtworkUrl => M::libvlc_meta_ArtworkURL,
            Meta::Url => M::libvlc_meta_URL,
            Meta::Description => M::libvlc_meta_Description,
            Meta::Publisher => M::libvlc_meta_Publisher,
        }
    }
}

/// A reference-counted libVLC media item.
pub struct Media(NonNull<sys::libvlc_media_t>);

unsafe impl Send for Media {}
unsafe impl Sync for Media {}

impl Media {
    pub fn from_path(path: &Path) -> Option<Media> {
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        NonNull::new(unsafe { sys::libvlc_media_new_path(c.as_ptr()) }).map(Media)
    }

    /// A URL such as `https://…`, `file:///…` or `smb://…`.
    pub fn from_location(mrl: &str) -> Option<Media> {
        let c = CString::new(mrl).ok()?;
        NonNull::new(unsafe { sys::libvlc_media_new_location(c.as_ptr()) }).map(Media)
    }

    /// A media read through `source` instead of by libVLC itself. Not
    /// seekable: meant for live streams.
    pub fn from_source(source: Arc<dyn InputSource>) -> Option<Media> {
        // libVLC may call `open` again (e.g. replays) for as long as the media
        // lives, and gives no notice when that ends: the opaque is leaked.
        // It is one small allocation per stream played.
        let opaque = Box::into_raw(Box::new(source));
        let p = unsafe { sys::libvlc_media_new_callbacks(&SOURCE_CBS, opaque.cast()) };
        NonNull::new(p).map(Media)
    }

    /// Wraps a pointer libVLC lent us, taking a new reference.
    unsafe fn retained(p: *mut sys::libvlc_media_t) -> Option<Media> {
        NonNull::new(p).map(|p| {
            unsafe { sys::libvlc_media_retain(p.as_ptr()) };
            Media(p)
        })
    }

    pub fn add_option(&self, opt: &str) {
        let c = CString::new(opt).unwrap();
        unsafe { sys::libvlc_media_add_option(self.0.as_ptr(), c.as_ptr()) }
    }

    pub fn mrl(&self) -> String {
        unsafe { take_cstr(sys::libvlc_media_get_mrl(self.0.as_ptr())) }.unwrap_or_default()
    }

    pub fn meta(&self, m: Meta) -> Option<String> {
        unsafe { take_cstr(sys::libvlc_media_get_meta(self.0.as_ptr(), m.raw())) }
            .filter(|s| !s.is_empty())
    }

    /// Duration in microseconds, if known.
    pub fn duration_us(&self) -> Option<i64> {
        let d = unsafe { sys::libvlc_media_get_duration(self.0.as_ptr()) };
        (d >= 0).then_some(d)
    }

    /// True if both refer to the same libVLC media object.
    pub fn same(&self, other: &Media) -> bool {
        self.0 == other.0
    }
}

impl Clone for Media {
    fn clone(&self) -> Self {
        unsafe { sys::libvlc_media_retain(self.0.as_ptr()) };
        Media(self.0)
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe { sys::libvlc_media_release(self.0.as_ptr()) }
    }
}

impl std::fmt::Debug for Media {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Media({})", self.mrl())
    }
}

// ----- Custom inputs --------------------------------------------------------

/// Supplies the bytes of a media (e.g. an internet radio stream).
pub trait InputSource: Send + Sync + 'static {
    /// Opens a fresh reader, and the total size if known. Called on a libVLC
    /// thread; may block.
    fn open(&self) -> Option<(Box<dyn std::io::Read + Send>, Option<u64>)>;
}

type Reader = Box<dyn std::io::Read + Send>;

static SOURCE_CBS: sys::libvlc_media_open_cbs = sys::libvlc_media_open_cbs {
    version: 0,
    open: Some(src_open),
    read: Some(src_read),
    seek: None,
    close: Some(src_close),
};

unsafe extern "C" fn src_open(opaque: *mut c_void, datap: *mut *mut c_void, sizep: *mut u64) -> c_int {
    let source = unsafe { &*(opaque as *const Arc<dyn InputSource>) };
    match source.open() {
        Some((reader, size)) => unsafe {
            *datap = Box::into_raw(Box::new(reader)).cast();
            *sizep = size.unwrap_or(u64::MAX);
            0
        },
        None => -1,
    }
}

unsafe extern "C" fn src_read(data: *mut c_void, buf: *mut u8, len: usize) -> isize {
    let reader = unsafe { &mut *(data as *mut Reader) };
    let buf = unsafe { std::slice::from_raw_parts_mut(buf, len) };
    loop {
        match reader.read(buf) {
            Ok(n) => return n as isize,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return -1,
        }
    }
}

unsafe extern "C" fn src_close(data: *mut c_void) {
    if !data.is_null() {
        drop(unsafe { Box::from_raw(data as *mut Reader) });
    }
}

// ----- Player events --------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Opening,
    Playing,
    Paused,
    Stopped,
    Stopping,
    Error,
}

impl State {
    fn from_raw(s: sys::libvlc_state_t) -> State {
        use sys::libvlc_state_t as S;
        match s {
            S::libvlc_Opening => State::Opening,
            S::libvlc_Playing => State::Playing,
            S::libvlc_Paused => State::Paused,
            S::libvlc_Stopped => State::Stopped,
            S::libvlc_Stopping => State::Stopping,
            S::libvlc_Error => State::Error,
            _ => State::Idle,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Error,
    EndOfStream,
    User,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// The player moved on to this media (also after gapless transitions).
    MediaChanged(Option<Media>),
    MediaStopping(Media, StopReason),
    State(State),
    /// 0.0 to 1.0.
    Buffering(f32),
    /// Microseconds and 0.0–1.0.
    Position(i64, f64),
    /// Microseconds.
    Length(i64),
    MetaChanged(Media),
    Parsed(Media),
}

type Handler = dyn Fn(Event) + Send + Sync + 'static;

struct Callbacks {
    cbs: sys::libvlc_media_player_cbs,
    handler: Box<Handler>,
}

unsafe fn handler<'a>(opaque: *mut c_void) -> &'a Handler {
    unsafe { &*(*(opaque as *const Callbacks)).handler }
}

unsafe extern "C" fn on_media_changed(o: *mut c_void, m: *mut sys::libvlc_media_t) {
    unsafe { handler(o)(Event::MediaChanged(Media::retained(m))) }
}
unsafe extern "C" fn on_media_stopping(
    o: *mut c_void,
    m: *mut sys::libvlc_media_t,
    r: sys::libvlc_stopping_reason_t,
) {
    use sys::libvlc_stopping_reason_t as R;
    let reason = match r {
        R::libvlc_stopping_reason_eos => StopReason::EndOfStream,
        R::libvlc_stopping_reason_user => StopReason::User,
        _ => StopReason::Error,
    };
    if let Some(m) = unsafe { Media::retained(m) } {
        unsafe { handler(o)(Event::MediaStopping(m, reason)) }
    }
}
unsafe extern "C" fn on_state_changed(o: *mut c_void, s: sys::libvlc_state_t) {
    unsafe { handler(o)(Event::State(State::from_raw(s))) }
}
unsafe extern "C" fn on_buffering_changed(o: *mut c_void, b: f32) {
    unsafe { handler(o)(Event::Buffering(b)) }
}
unsafe extern "C" fn on_position_changed(o: *mut c_void, t: sys::libvlc_time_t, p: f64) {
    unsafe { handler(o)(Event::Position(t, p)) }
}
unsafe extern "C" fn on_length_changed(o: *mut c_void, l: sys::libvlc_time_t) {
    unsafe { handler(o)(Event::Length(l)) }
}
unsafe extern "C" fn on_media_meta_changed(o: *mut c_void, m: *mut sys::libvlc_media_t) {
    if let Some(m) = unsafe { Media::retained(m) } {
        unsafe { handler(o)(Event::MetaChanged(m)) }
    }
}
unsafe extern "C" fn on_media_parsed(o: *mut c_void, m: *mut sys::libvlc_media_t) {
    if let Some(m) = unsafe { Media::retained(m) } {
        unsafe { handler(o)(Event::Parsed(m)) }
    }
}

// ----- Audio callbacks ------------------------------------------------------

/// Receives decoded audio instead of libVLC playing it.
///
/// Samples are interleaved 32-bit floats. `date_us` is the system time
/// (CLOCK_MONOTONIC, microseconds, like `g_get_monotonic_time`) at which
/// libVLC wants the first sample to be heard.
pub trait AudioSink: Send + Sync + 'static {
    /// A new stream is starting. Return the rate and channel count to receive
    /// (libVLC converts to them), or None to refuse the stream.
    fn setup(&self, rate: u32, channels: u32) -> Option<(u32, u32)>;
    fn play(&self, samples: &[f32], channels: u32, date_us: i64);
    fn pause(&self, date_us: i64);
    fn resume(&self, date_us: i64);
    fn flush(&self);
    /// Called at the end of a stream; return once queued audio has played.
    fn drain(&self);
    fn cleanup(&self) {}
}

struct SinkHolder {
    sink: Arc<dyn AudioSink>,
    channels: AtomicU32,
}

unsafe fn sink<'a>(o: *mut c_void) -> &'a SinkHolder {
    unsafe { &*(o as *const SinkHolder) }
}

unsafe extern "C" fn a_setup(
    opaque: *mut *mut c_void,
    format: *mut c_char,
    rate: *mut c_uint,
    channels: *mut c_uint,
) -> c_int {
    unsafe {
        let h = sink(*opaque);
        match h.sink.setup(*rate, *channels) {
            Some((r, c)) => {
                ptr::copy_nonoverlapping(c"FL32".as_ptr(), format, 4);
                *rate = r;
                *channels = c;
                h.channels.store(c, Ordering::Relaxed);
                0
            }
            None => -1,
        }
    }
}
unsafe extern "C" fn a_cleanup(o: *mut c_void) {
    unsafe { sink(o).sink.cleanup() }
}
unsafe extern "C" fn a_play(o: *mut c_void, samples: *const c_void, count: c_uint, pts: i64) {
    unsafe {
        let h = sink(o);
        let ch = h.channels.load(Ordering::Relaxed).max(1);
        let s = std::slice::from_raw_parts(samples as *const f32, count as usize * ch as usize);
        h.sink.play(s, ch, pts);
    }
}
unsafe extern "C" fn a_pause(o: *mut c_void, pts: i64) {
    unsafe { sink(o).sink.pause(pts) }
}
unsafe extern "C" fn a_resume(o: *mut c_void, pts: i64) {
    unsafe { sink(o).sink.resume(pts) }
}
unsafe extern "C" fn a_flush(o: *mut c_void) {
    unsafe { sink(o).sink.flush() }
}
unsafe extern "C" fn a_drain(o: *mut c_void) {
    unsafe { sink(o).sink.drain() }
}

// ----- Player ---------------------------------------------------------------

pub struct Player {
    raw: NonNull<sys::libvlc_media_player_t>,
    // Both must outlive the player; they are freed after it in Drop.
    callbacks: *mut Callbacks,
    sink: Option<*mut SinkHolder>,
}

unsafe impl Send for Player {}
unsafe impl Sync for Player {}

impl Player {
    /// Creates a player. `on_event` runs on libVLC threads.
    pub fn new(inst: &Instance, on_event: impl Fn(Event) + Send + Sync + 'static) -> Option<Player> {
        // Zeroed: every callback we don't set stays NULL, whatever fields
        // newer libVLC versions add before we regenerate the bindings.
        let mut cbs: sys::libvlc_media_player_cbs = unsafe { std::mem::zeroed() };
        cbs.version = 0;
        cbs.on_media_changed = Some(on_media_changed);
        cbs.on_media_stopping = Some(on_media_stopping);
        cbs.on_state_changed = Some(on_state_changed);
        cbs.on_buffering_changed = Some(on_buffering_changed);
        cbs.on_position_changed = Some(on_position_changed);
        cbs.on_length_changed = Some(on_length_changed);
        cbs.on_media_meta_changed = Some(on_media_meta_changed);
        cbs.on_media_parsed = Some(on_media_parsed);
        let callbacks = Box::into_raw(Box::new(Callbacks { cbs, handler: Box::new(on_event) }));
        let raw = unsafe {
            sys::libvlc_media_player_new(inst.0.as_ptr(), &(*callbacks).cbs, callbacks.cast())
        };
        match NonNull::new(raw) {
            Some(raw) => Some(Player { raw, callbacks, sink: None }),
            None => {
                drop(unsafe { Box::from_raw(callbacks) });
                None
            }
        }
    }

    /// Routes decoded audio to `sink` instead of libVLC's own outputs.
    /// Call once, before the first `play`.
    pub fn set_audio_sink(&mut self, s: Arc<dyn AudioSink>) {
        assert!(self.sink.is_none(), "audio sink already set");
        let holder = Box::into_raw(Box::new(SinkHolder { sink: s, channels: AtomicU32::new(2) }));
        unsafe {
            let p = self.raw.as_ptr();
            sys::libvlc_audio_set_callbacks(
                p,
                Some(a_play),
                Some(a_pause),
                Some(a_resume),
                Some(a_flush),
                Some(a_drain),
                holder.cast(),
            );
            sys::libvlc_audio_set_format_callbacks(p, Some(a_setup), Some(a_cleanup));
        }
        self.sink = Some(holder);
    }

    /// Replaces the current (and next) media; playback starts with `play`.
    pub fn set_media(&self, m: Option<&Media>) {
        let p = m.map_or(ptr::null_mut(), |m| m.0.as_ptr());
        unsafe { sys::libvlc_media_player_set_media(self.raw.as_ptr(), p) }
    }

    /// Queues the media to play right after the current one, without a gap.
    pub fn set_next_media(&self, m: Option<&Media>) {
        let p = m.map_or(ptr::null_mut(), |m| m.0.as_ptr());
        unsafe { sys::libvlc_media_player_set_next_media(self.raw.as_ptr(), p) }
    }

    pub fn media(&self) -> Option<Media> {
        let p = unsafe { sys::libvlc_media_player_get_media(self.raw.as_ptr()) };
        NonNull::new(p).map(Media) // get_media already returned a reference
    }

    pub fn play(&self) -> bool {
        unsafe { sys::libvlc_media_player_play(self.raw.as_ptr()) == 0 }
    }

    pub fn set_pause(&self, pause: bool) {
        unsafe { sys::libvlc_media_player_set_pause(self.raw.as_ptr(), pause as c_int) }
    }

    pub fn stop(&self) {
        unsafe { sys::libvlc_media_player_stop_async(self.raw.as_ptr()) };
    }

    pub fn is_playing(&self) -> bool {
        unsafe { sys::libvlc_media_player_is_playing(self.raw.as_ptr()) }
    }

    pub fn state(&self) -> State {
        State::from_raw(unsafe { sys::libvlc_media_player_get_state(self.raw.as_ptr()) })
    }

    /// Microseconds, if a media is loaded.
    pub fn time_us(&self) -> Option<i64> {
        let t = unsafe { sys::libvlc_media_player_get_time(self.raw.as_ptr()) };
        (t >= 0).then_some(t)
    }

    pub fn length_us(&self) -> Option<i64> {
        let t = unsafe { sys::libvlc_media_player_get_length(self.raw.as_ptr()) };
        (t > 0).then_some(t)
    }

    pub fn seek_us(&self, t: i64) {
        unsafe { sys::libvlc_media_player_set_time(self.raw.as_ptr(), t, false) };
    }

    pub fn is_seekable(&self) -> bool {
        unsafe { sys::libvlc_media_player_is_seekable(self.raw.as_ptr()) }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            sys::libvlc_media_player_release(self.raw.as_ptr());
            drop(Box::from_raw(self.callbacks));
            if let Some(h) = self.sink {
                drop(Box::from_raw(h));
            }
        }
    }
}
