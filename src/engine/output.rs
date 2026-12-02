//! Muzik's own audio output: libVLC decodes, we play to PipeWire.
//!
//! libVLC hands over audio up to ~2 s before it is due, each block with the
//! system time it should be heard (its "date"). The [`Timeline`] queues the
//! blocks and the PipeWire process callback pulls from it, lining audio up
//! with the time the buffer being filled will reach the speakers. A stream's
//! first audio starts exactly on its date; after that, drift (libVLC's clock
//! against the sound card's, or a live stream's clock recovery) is absorbed
//! by playing up to 0.1 % faster or slower, and only gross jumps are fixed by
//! dropping audio or inserting silence. That keeps libVLC's position reports
//! true without audible corrections.
//!
//! Gapless: at the end of a track libVLC drains, flushes and sets up a new
//! stream. Drain returns at once; the flush that follows a drain keeps the
//! queued tail; and the next track's blocks are shifted to start right where
//! the tail ends. Audio is always asked for as 48 kHz stereo float, so one
//! PipeWire stream serves every track whatever its format.
//!
//! Each block remembers which media it belongs to (a generation number the
//! engine bumps on every media change), so the UI can follow what is heard
//! rather than what libVLC is decoding.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use pipewire as pw;
use pw::spa;

use super::analyzer::{Analyzer, FrameLog};

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
const CH: usize = CHANNELS as usize;
/// Microseconds per frame.
const FRAME_US: f64 = 1e6 / RATE as f64;
/// Drift up to this much is absorbed by playing very slightly faster or
/// slower; beyond it audio is dropped or silence is inserted.
const HARD_LIMIT_US: f64 = 250_000.0;
/// The most the playback speed is adjusted to absorb drift (0.1 %, inaudible).
const MAX_SPEED_ADJUST: f64 = 0.001;
/// Drift is worked off over about this long.
const DRIFT_TIME_CONSTANT_US: f64 = 5_000_000.0;
/// A stream's first audio is lined up with its date to within this.
const START_TOLERANCE_US: f64 = 500.0;
/// Within a stream, blocks dated closer than this to the end of the previous
/// one follow it seamlessly (decoders' small jumps, e.g. Opus pre-skip).
const CONTIGUOUS_US: f64 = 100_000.0;
/// Most audio we accept ahead of time; play() waits beyond it.
const MAX_QUEUED_US: i64 = 4_000_000;

fn frames_to_us(frames: usize) -> i64 {
    (frames as f64 * FRAME_US).round() as i64
}

/// A run of contiguous audio from one media generation.
struct Segment {
    generation: u64,
    /// When the frame at `samples[0]` is heard (libVLC's date + shift), µs.
    start: f64,
    /// Our timeline minus libVLC's dates, for mapping back to media time.
    shift: f64,
    /// Interleaved stereo.
    samples: VecDeque<f32>,
    /// Read position within the first frames, for speed adjustment.
    frac: f64,
    /// Not started yet, and to be lined up exactly with its date.
    exact: bool,
}

impl Segment {
    fn frames(&self) -> usize {
        self.samples.len() / CH
    }
    /// When the frame being read now is heard.
    fn date(&self) -> f64 {
        self.start + self.frac * FRAME_US
    }
    fn end(&self) -> f64 {
        self.start + self.frames() as f64 * FRAME_US
    }
    /// Drops `k` whole frames from the front.
    fn consume(&mut self, k: usize) {
        let k = k.min(self.frames());
        self.samples.drain(..k * CH);
        self.start += k as f64 * FRAME_US;
    }
}

/// What is reaching the speakers at a given time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Audible {
    /// The media generation being heard.
    pub generation: u64,
    /// When (CLOCK_MONOTONIC µs) it is heard…
    pub at: i64,
    /// …and the libVLC date of the sample heard then. Map it to a media time
    /// with a position report libVLC made for the same generation.
    pub vlc_date: i64,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Corrections {
    pub silences: u64,
    pub silence_us: i64,
    pub drops: u64,
    pub dropped_us: i64,
}

#[derive(Default)]
pub struct Timeline {
    segments: VecDeque<Segment>,
    generation: u64,
    /// The current stream's shift, once its first block has arrived.
    shift: Option<f64>,
    drained: bool,
    /// The new stream follows a drained one whose tail is still queued.
    follow_tail: bool,
    paused_at: Option<i64>,
    pub audible: Option<Audible>,
    /// Hard corrections made (for the log).
    pub corrections: Corrections,
    /// Latest drift seen (µs, positive: audio due later than played).
    pub drift_us: f64,
}

impl Timeline {
    /// A new libVLC stream starts, belonging to media generation `generation`.
    pub fn setup(&mut self, generation: u64) {
        self.generation = generation;
        self.shift = None;
        self.follow_tail = self.drained && !self.segments.is_empty();
        self.drained = false;
        self.paused_at = None;
    }

    pub fn push(&mut self, samples: &[f32], date: i64) {
        let date = date as f64;
        let follow = self.follow_tail;
        let shift = *self.shift.get_or_insert_with(|| match self.segments.back() {
            // Gapless: start exactly where the previous track's tail ends,
            // whichever side of it libVLC dated this one.
            Some(s) if follow => s.end() - date,
            // Never play anything over what is still queued.
            Some(s) => (s.end() - date).max(0.0),
            None => 0.0,
        });
        self.follow_tail = false;
        let start = date + shift;
        if let Some(last) = self.segments.back_mut()
            && (start - last.end()).abs() < CONTIGUOUS_US
        {
            if last.generation == self.generation {
                // Keep following libVLC's clock: once playing, re-date what
                // is queued by this block's small offset (playback speed
                // works it off). Before that, the first block's date rules.
                if !last.exact {
                    last.start += start - last.end();
                }
                last.samples.extend(samples);
                return;
            }
            // The next track, straight after the last one.
            let start = last.end();
            self.segments.push_back(Segment {
                generation: self.generation,
                start,
                shift: start - date,
                samples: samples.iter().copied().collect(),
                frac: 0.0,
                exact: false,
            });
            return;
        }
        self.segments.push_back(Segment {
            generation: self.generation,
            start,
            shift,
            samples: samples.iter().copied().collect(),
            frac: 0.0,
            exact: true,
        });
    }

    /// How far ahead the queue reaches (µs, CLOCK_MONOTONIC).
    pub fn queued_until(&self) -> Option<i64> {
        self.segments.back().map(|s| s.end() as i64)
    }

    pub fn pause(&mut self, date: i64) {
        self.paused_at.get_or_insert(date);
    }

    pub fn resume(&mut self, date: i64) {
        if let Some(p) = self.paused_at.take() {
            let delta = (date - p).max(0) as f64;
            for s in &mut self.segments {
                s.start += delta;
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// libVLC flushes on seek and stop, and also right after draining a
    /// finished track; that last one must not cut the track's tail.
    pub fn flush(&mut self) {
        if self.drained {
            return;
        }
        self.clear();
    }

    pub fn drain(&mut self) {
        self.drained = true;
    }

    /// Drops everything queued, e.g. when the user skips or stops.
    pub fn clear(&mut self) {
        self.segments.clear();
        self.shift = None;
        self.follow_tail = false;
        self.audible = None;
    }

    /// Fills `out` (interleaved stereo) with what is due from time `t_out` on.
    pub fn fill(&mut self, out: &mut [f32], t_out: i64) {
        let n = out.len() / CH;
        if self.paused_at.is_some() {
            out.fill(0.0);
            return;
        }
        let mut i = 0;
        let mut heard = None;
        while i < n {
            let cursor = t_out as f64 + i as f64 * FRAME_US;
            let more_queued = self.segments.len() > 1;
            let Some(s) = self.segments.front_mut() else {
                out[i * CH..].fill(0.0);
                break;
            };
            if s.frames() == 0 {
                self.segments.pop_front();
                continue;
            }
            let err = s.date() - cursor;
            let limit = if s.exact { START_TOLERANCE_US } else { HARD_LIMIT_US };
            if err > limit {
                // Early: play silence until it is due.
                let k = ((err / FRAME_US) as usize).clamp(1, n - i);
                out[i * CH..(i + k) * CH].fill(0.0);
                i += k;
                if !s.exact {
                    self.corrections.silences += 1;
                    self.corrections.silence_us += frames_to_us(k);
                }
                continue;
            }
            if err < -limit {
                // Late: skip what should already have been heard.
                let k = ((-err / FRAME_US).ceil() as usize).clamp(1, s.frames());
                s.consume(k);
                s.frac = 0.0;
                if !s.exact {
                    self.corrections.drops += 1;
                    self.corrections.dropped_us += frames_to_us(k);
                }
                continue;
            }
            s.exact = false;
            self.drift_us = err;
            if heard.is_none() {
                heard = Some(Audible {
                    generation: s.generation,
                    at: t_out,
                    vlc_date: (s.date() - s.shift - i as f64 * FRAME_US).round() as i64,
                });
            }
            // Absorb drift by playing a touch faster or slower.
            let speed = 1.0 - (err / DRIFT_TIME_CONSTANT_US).clamp(-MAX_SPEED_ADJUST, MAX_SPEED_ADJUST);
            let frames = s.frames();
            while i < n {
                let idx = s.frac as usize;
                if idx + 1 >= frames {
                    break;
                }
                let t = (s.frac - idx as f64) as f32;
                let (a, b) = (idx * CH, (idx + 1) * CH);
                for c in 0..CH {
                    out[i * CH + c] = s.samples[a + c] + (s.samples[b + c] - s.samples[a + c]) * t;
                }
                i += 1;
                s.frac += speed;
            }
            let whole = s.frac as usize;
            s.consume(whole);
            s.frac -= whole as f64;
            if s.frames() <= 1 && i < n {
                // The segment's last frame (more may yet be appended to it).
                if s.frames() == 1 && more_queued {
                    out[i * CH..(i + 1) * CH].copy_from_slice(&[s.samples[0], s.samples[1]]);
                    i += 1;
                    self.segments.pop_front();
                } else if s.frames() == 0 {
                    self.segments.pop_front();
                } else {
                    // Starved: wait for more audio.
                    out[i * CH..].fill(0.0);
                    break;
                }
            }
        }
        if heard.is_some() {
            self.audible = heard;
        }
    }
}

/// State shared by libVLC's threads, the PipeWire thread and the UI.
pub struct Shared {
    pub timeline: Mutex<Timeline>,
    space: Condvar,
    pub frames: Mutex<FrameLog>,
    /// Linear gain as f32 bits.
    volume: AtomicU32,
    /// The media generation libVLC is decoding (set by the engine).
    pub decoding_gen: AtomicU64,
    /// Whether the PipeWire stream is running.
    pub connected: AtomicBool,
}

impl Shared {
    pub fn set_volume(&self, linear: f32) {
        self.volume.store(linear.clamp(0.0, 1.5).to_bits(), Ordering::Relaxed);
    }
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }
}

pub struct Output {
    pub shared: Arc<Shared>,
    quit: pw::channel::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Output {
    pub fn start() -> Output {
        let shared = Arc::new(Shared {
            timeline: Mutex::new(Timeline::default()),
            space: Condvar::new(),
            frames: Mutex::new(FrameLog::default()),
            volume: AtomicU32::new(1f32.to_bits()),
            decoding_gen: AtomicU64::new(0),
            connected: AtomicBool::new(false),
        });
        let (quit, quit_rx) = pw::channel::channel();
        let s = shared.clone();
        let thread = thread::Builder::new()
            .name("muzik-pipewire".into())
            .spawn(move || {
                if let Err(e) = run(s, quit_rx) {
                    log::error!("PipeWire output failed: {e}");
                }
            })
            .expect("spawn PipeWire thread");
        Output { shared, quit, thread: Some(thread) }
    }

    /// Drops all queued audio at once (skip, stop, new selection).
    pub fn clear(&self) {
        self.shared.timeline.lock().unwrap().clear();
        self.shared.space.notify_all();
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The libVLC side: receives decoded audio.
pub struct Sink(pub Arc<Shared>);

impl vlc::AudioSink for Sink {
    fn setup(&self, rate: u32, channels: u32) -> Option<(u32, u32)> {
        let generation = self.0.decoding_gen.load(Ordering::SeqCst);
        log::debug!("stream for media {generation}: {rate} Hz, {channels} ch → {RATE} Hz stereo");
        self.0.timeline.lock().unwrap().setup(generation);
        Some((RATE, CHANNELS))
    }

    fn play(&self, samples: &[f32], _channels: u32, date_us: i64) {
        let mut tl = self.0.timeline.lock().unwrap();
        // Don't let a fast decoder run arbitrarily far ahead.
        while tl
            .queued_until()
            .is_some_and(|end| end - monotonic_us() > MAX_QUEUED_US)
            && !tl.is_paused()
        {
            let (g, timeout) = self.0.space.wait_timeout(tl, Duration::from_millis(100)).unwrap();
            tl = g;
            if timeout.timed_out() && !self.0.connected.load(Ordering::Relaxed) {
                break;
            }
        }
        tl.push(samples, date_us);
    }

    fn pause(&self, date_us: i64) {
        self.0.timeline.lock().unwrap().pause(date_us);
    }

    fn resume(&self, date_us: i64) {
        self.0.timeline.lock().unwrap().resume(date_us);
    }

    fn flush(&self) {
        self.0.timeline.lock().unwrap().flush();
        self.0.space.notify_all();
    }

    fn drain(&self) {
        self.0.timeline.lock().unwrap().drain();
    }
}

pub fn monotonic_us() -> i64 {
    let mut ts = libc_timespec { tv_sec: 0, tv_nsec: 0 };
    // CLOCK_MONOTONIC, the clock of libVLC's dates and g_get_monotonic_time.
    unsafe { clock_gettime(1, &mut ts) };
    ts.tv_sec * 1_000_000 + ts.tv_nsec / 1000
}

#[repr(C)]
struct libc_timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

unsafe extern "C" {
    fn clock_gettime(clk: i32, ts: *mut libc_timespec) -> i32;
}

struct RtData {
    shared: Arc<Shared>,
    analyzer: Analyzer,
    last_log: i64,
}

fn run(shared: Arc<Shared>, quit: pw::channel::Receiver<()>) -> Result<(), pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;

    let _quit = quit.attach(mainloop.loop_(), {
        let ml = mainloop.clone();
        move |_| ml.quit()
    });

    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Music",
        *pw::keys::APP_NAME => "Muzik",
        *pw::keys::APP_ID => crate::APP_ID,
        *pw::keys::APP_ICON_NAME => crate::APP_ID,
        *pw::keys::NODE_NAME => "muzik",
        *pw::keys::NODE_DESCRIPTION => "Muzik",
        *pw::keys::NODE_LATENCY => "1024/48000",
        *pw::keys::AUDIO_CHANNELS => "2",
    };
    // For tests: play to a particular sink (e.g. a null sink) instead.
    if let Ok(target) = std::env::var("MUZIK_PW_TARGET") {
        props.insert("target.object", target);
        props.insert("node.dont-reconnect", "true");
    }

    let stream = pw::stream::StreamBox::new(&core, "Muzik", props)?;
    let data = RtData { shared: shared.clone(), analyzer: Analyzer::new(RATE), last_log: 0 };

    let _listener = stream
        .add_local_listener_with_user_data(data)
        .state_changed(|_, d, old, new| {
            log::debug!("PipeWire stream {old:?} → {new:?}");
            d.shared
                .connected
                .store(matches!(new, pw::stream::StreamState::Streaming), Ordering::Relaxed);
        })
        .process(process)
        .register()?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(CHANNELS);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let values: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::sys::SPA_TYPE_OBJECT_Format,
            id: spa::sys::SPA_PARAM_EnumFormat,
            properties: info.into(),
        }),
    )
    .expect("serialize format")
    .0
    .into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&values).unwrap()];

    stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;

    mainloop.run();
    shared.connected.store(false, Ordering::Relaxed);
    Ok(())
}

fn process(stream: &pw::stream::Stream, d: &mut RtData) {
    // When the buffer we fill now reaches the speakers.
    let t_out = match stream.time() {
        Ok(t) if t.now() != 0 => {
            let rate = t.rate();
            let delay_us = if rate.denom != 0 {
                t.delay() * 1_000_000 * rate.num as i64 / rate.denom as i64
            } else {
                0
            };
            t.now() / 1000 + delay_us + frames_to_us(t.buffered() as usize)
        }
        _ => monotonic_us(),
    };
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let requested = buffer.requested() as usize;
    let datas = buffer.datas_mut();
    let data = &mut datas[0];
    let stride = 4 * CHANNELS as usize;
    let mut n_frames = 0;
    if let Some(bytes) = data.data() {
        let max = bytes.len() / stride;
        n_frames = if requested > 0 { requested.min(max) } else { max };
        let (pre, out, _) = unsafe { bytes[..n_frames * stride].align_to_mut::<f32>() };
        if pre.is_empty() {
            let paused = {
                let mut tl = d.shared.timeline.lock().unwrap();
                tl.fill(out, t_out);
                if t_out - d.last_log > 10_000_000 {
                    log::debug!("drift {:.1} ms; corrections so far: {:?}", tl.drift_us / 1000.0, tl.corrections);
                    d.last_log = t_out;
                }
                tl.is_paused()
            };
            d.shared.space.notify_all();
            if !paused {
                let frame = d.analyzer.analyse(out, t_out);
                if let Ok(mut log) = d.shared.frames.try_lock() {
                    log.push(frame);
                }
            }
            let gain = d.shared.volume();
            if gain != 1.0 {
                out.iter_mut().for_each(|s| *s *= gain);
            }
        } else {
            n_frames = 0;
        }
    }
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = stride as i32;
    *chunk.size_mut() = (n_frames * stride) as u32;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(frames: usize, v: f32) -> Vec<f32> {
        vec![v; frames * CHANNELS as usize]
    }

    #[test]
    fn plays_on_time_and_pads_early_audio() {
        let mut tl = Timeline::default();
        tl.setup(1);
        // Due 100 ms after t=0.
        tl.push(&block(4800, 0.5), 100_000);
        let mut out = vec![9.0; 9600 * 2];
        tl.fill(&mut out, 0);
        // The first ~100 ms are silence, then the block.
        assert_eq!(out[0], 0.0);
        assert_eq!(out[4700 * 2], 0.0);
        assert_eq!(out[4800 * 2 + 10], 0.5);
        assert_eq!(tl.audible.unwrap().generation, 1);
    }

    #[test]
    fn drops_late_audio() {
        let mut tl = Timeline::default();
        tl.setup(1);
        // Due at 0 but we are already at 50 ms: the first 50 ms are skipped.
        let mut s = block(4800, 0.1);
        for (i, f) in s.chunks_mut(2).enumerate() {
            f[0] = i as f32;
        }
        tl.push(&s, 0);
        let mut out = vec![0.0; 100 * 2];
        tl.fill(&mut out, 50_000);
        assert_eq!(out[0], 2400.0);
    }

    #[test]
    fn next_track_follows_the_drained_tail_without_a_gap() {
        let mut tl = Timeline::default();
        tl.setup(1);
        tl.push(&block(48_000, 0.1), 0); // 0..1 s
        tl.drain();
        tl.flush(); // must keep the tail
        tl.setup(2);
        tl.push(&block(48_000, 0.2), 200_000); // libVLC dates it at 0.2 s
        let mut out = vec![0.0; 96_000 * 2];
        tl.fill(&mut out, 0);
        assert_eq!(out[47_999 * 2], 0.1);
        assert_eq!(out[48_000 * 2], 0.2);
        // (The very last queued frame waits for more audio to follow it.)
        assert_eq!(out[95_998 * 2], 0.2);
        let a = tl.audible.unwrap();
        assert_eq!(a.generation, 1, "first sample of this fill is track 1");
        // Heard position of track 2 maps back to libVLC's own dates.
        let mut out = vec![0.0; 10 * 2];
        tl.push(&block(48_000, 0.2), 1_200_000);
        tl.fill(&mut out, 2_000_000);
        let a = tl.audible.unwrap();
        assert_eq!(a.generation, 2);
        assert!((a.vlc_date - (2_000_000 - 800_000)).abs() < 100, "{}", a.vlc_date);
    }

    #[test]
    fn next_track_dated_late_still_has_no_gap() {
        let mut tl = Timeline::default();
        tl.setup(1);
        tl.push(&block(4800, 0.1), 0); // 0..100 ms
        tl.drain();
        tl.flush();
        tl.setup(2);
        tl.push(&block(4800, 0.2), 130_000); // libVLC leaves a 30 ms gap
        let mut out = vec![0.0; 9600 * 2];
        tl.fill(&mut out, 0);
        assert_eq!(out[4799 * 2], 0.1);
        assert_eq!(out[4800 * 2], 0.2);
        assert_eq!(tl.corrections.silences, 0);
    }

    #[test]
    fn small_date_jumps_within_a_stream_play_seamlessly() {
        let mut tl = Timeline::default();
        tl.setup(1);
        tl.push(&block(4800, 0.1), 0); // 0..100 ms
        tl.push(&block(4800, 0.2), 106_500); // dated 6.5 ms late (pre-skip)
        let mut out = vec![0.0; 9500 * 2];
        tl.fill(&mut out, 0);
        // No silence between the blocks.
        let (lo, hi) = out.iter().fold((1f32, 0f32), |(l, h), &s| (l.min(s), h.max(s)));
        assert!(lo > 0.099 && hi < 0.201, "{lo} {hi}");
        assert_eq!(out[9400 * 2], 0.2);
        assert_eq!(tl.corrections, Corrections::default());
    }

    #[test]
    fn slow_clock_drift_is_absorbed_without_corrections() {
        // libVLC's clock runs 0.05 % slow against the sound card.
        let mut tl = Timeline::default();
        tl.setup(1);
        let block = 1024;
        let mut date = 0.0;
        let mut out = vec![0.0; block * 2];
        for k in 0..(48_000 * 20 / block) {
            tl.push(&vec![0.25; block * 2], date as i64);
            date += block as f64 * FRAME_US * 1.0005;
            if k >= 4 {
                // The output runs a few blocks behind delivery.
                let t = ((k - 4) * block) as f64 * FRAME_US;
                tl.fill(&mut out, t as i64);
                assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-6), "gap at block {k}");
            }
        }
        assert_eq!(tl.corrections, Corrections::default());
        assert!(tl.drift_us.abs() < 6_000.0, "drift {} µs", tl.drift_us);
    }

    #[test]
    fn seek_flush_clears_and_resume_shifts() {
        let mut tl = Timeline::default();
        tl.setup(1);
        tl.push(&block(48_000, 0.1), 0);
        tl.flush();
        assert!(tl.queued_until().is_none());
        tl.push(&block(4800, 0.3), 0);
        tl.pause(0);
        let mut out = vec![1.0; 100];
        tl.fill(&mut out, 0);
        assert!(out.iter().all(|&s| s == 0.0));
        tl.resume(500_000);
        let mut out = vec![0.0; 100];
        tl.fill(&mut out, 500_000);
        assert_eq!(out[0], 0.3);
    }
}
