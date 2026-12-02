//! Playback: a libVLC player decoding into Muzik's PipeWire output.
//!
//! libVLC events arrive on libVLC threads; they are forwarded to the GTK main
//! loop over a channel. The engine also keeps, per media generation, a
//! reference point between libVLC's media time and its clock, so the time the
//! listener actually hears can be worked out from the output's [`Audible`].

pub mod analyzer;
pub mod output;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use output::{Output, Sink, monotonic_us};
pub use vlc::{Media, Meta, State, StopReason};

/// Events for the UI, delivered on the GTK main loop.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// libVLC started decoding `media` as generation `generation`. It is heard a
    /// little later; follow [`Engine::heard`] for what is audible.
    Decoding { generation: u64, media: Media },
    State(State),
    /// Metadata changed (tags parsed, or a stream's now-playing title).
    Meta(Media),
    /// libVLC reached the end of `media` (or failed on it).
    Ended(Media, StopReason),
}

#[derive(Default)]
struct Generations {
    media: HashMap<u64, Media>,
    /// generation → (media time µs, clock µs) from libVLC's latest position report.
    refs: HashMap<u64, (i64, i64)>,
}

/// What the listener hears now.
#[derive(Debug, Clone)]
pub struct Heard {
    pub generation: u64,
    pub media: Media,
    /// Position in the media, if known.
    pub time_us: Option<i64>,
}

pub struct Engine {
    // Field order is drop order: the player before the output it feeds.
    player: vlc::Player,
    output: Output,
    gens: Arc<Mutex<Generations>>,
    _instance: vlc::Instance,
}

impl Engine {
    pub fn new(events: async_channel::Sender<EngineEvent>) -> Result<Engine, String> {
        let instance = vlc::Instance::new(&["--no-video", "--no-stats", "--no-sub-autodetect-file"])
            .ok_or_else(|| {
                format!(
                    "libVLC could not start{}",
                    vlc::Instance::last_error().map(|e| format!(": {e}")).unwrap_or_default()
                )
            })?;
        instance.set_user_agent("Muzik", &format!("Muzik/{}", env!("CARGO_PKG_VERSION")));
        instance.set_app_id(crate::APP_ID, env!("CARGO_PKG_VERSION"), crate::APP_ID);
        log::info!("libVLC {}", vlc::version());

        let output = Output::start();
        let shared = output.shared.clone();
        let gens: Arc<Mutex<Generations>> = Arc::default();
        let g = gens.clone();
        let mut player = vlc::Player::new(&instance, move |e| {
            use vlc::Event as E;
            let ev = match e {
                E::MediaChanged(Some(media)) => {
                    let generation = shared.decoding_gen.fetch_add(1, Ordering::SeqCst) + 1;
                    let mut g = g.lock().unwrap();
                    g.media.insert(generation, media.clone());
                    // Keep only recent generations.
                    g.media.retain(|&k, _| k + 8 > generation);
                    g.refs.retain(|&k, _| k + 8 > generation);
                    EngineEvent::Decoding { generation, media }
                }
                E::MediaChanged(None) => return,
                E::Position(t, _) => {
                    let generation = shared.decoding_gen.load(Ordering::SeqCst);
                    g.lock().unwrap().refs.insert(generation, (t, monotonic_us()));
                    return;
                }
                E::State(s) => EngineEvent::State(s),
                E::MetaChanged(m) | E::Parsed(m) => EngineEvent::Meta(m),
                E::MediaStopping(m, r) => EngineEvent::Ended(m, r),
                E::Length(_) | E::Buffering(_) => return,
            };
            let _ = events.send_blocking(ev);
        })
        .ok_or("libVLC could not create a player")?;
        player.set_audio_sink(Arc::new(Sink(output.shared.clone())));

        Ok(Engine { player, output, gens, _instance: instance })
    }

    /// Plays `media` now, replacing whatever is playing.
    ///
    /// Queue what follows with [`Engine::set_next`] once libVLC reports it is
    /// decoding `media` ([`EngineEvent::Decoding`]): while playing, libVLC 4
    /// holds the new media in its "next" slot until the old one has stopped,
    /// so setting the next media straight away would replace it.
    pub fn play(&self, media: &Media) {
        self.output.clear();
        self.output.shared.frames.lock().unwrap().clear();
        self.player.set_media(Some(media));
        self.player.play();
    }

    /// Sets (or clears) the media to follow the one being decoded.
    pub fn set_next(&self, next: Option<&Media>) {
        self.player.set_next_media(next);
    }

    pub fn set_paused(&self, paused: bool) {
        self.player.set_pause(paused);
    }

    pub fn stop(&self) {
        self.player.stop();
        self.output.clear();
    }

    pub fn state(&self) -> State {
        self.player.state()
    }

    pub fn seek_us(&self, t: i64) {
        self.player.seek_us(t);
    }

    pub fn is_seekable(&self) -> bool {
        self.player.is_seekable()
    }

    /// Length of the media being decoded.
    pub fn length_us(&self) -> Option<i64> {
        self.player.length_us()
    }

    pub fn set_volume(&self, linear: f32) {
        self.output.shared.set_volume(linear);
    }

    /// The analysis frames for the graph.
    pub fn frames(&self) -> &Mutex<analyzer::FrameLog> {
        &self.output.shared.frames
    }

    /// What the listener hears now, and where in it they are.
    pub fn heard(&self) -> Option<Heard> {
        let (audible, paused) = {
            let tl = self.output.shared.timeline.lock().unwrap();
            (tl.audible?, tl.is_paused())
        };
        let g = self.gens.lock().unwrap();
        let media = g.media.get(&audible.generation)?.clone();
        let now = monotonic_us();
        // While playing, audio heard at `audible.at` moves on in real time.
        let elapsed = if paused { 0 } else { (now - audible.at).clamp(-500_000, 500_000) };
        let time_us = g
            .refs
            .get(&audible.generation)
            .map(|&(t, clock)| (t + (audible.vlc_date - clock) + elapsed).max(0));
        Some(Heard { generation: audible.generation, media, time_us })
    }
}
