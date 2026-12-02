//! Turns the audio being played into spectrum and level frames for the graph.
//!
//! A Rust port of Roomcast's `Feed` analysis: a 2048-point Hann-windowed FFT
//! of the mono mix, grouped into log-spaced bands from 40 Hz to 11 kHz (the
//! loudest bin in each band), shown as dB over a 60 dB range. Each frame is
//! stamped with the time it will be heard, so the graph can wait for it.

use std::collections::VecDeque;
use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{RealFftPlanner, RealToComplex};

pub const BANDS: usize = 40;
pub const FFT_SIZE: usize = 2048;
/// How much history the graph can look back on.
const HISTORY_US: i64 = 12_000_000;

#[derive(Clone, Debug)]
pub struct Frame {
    /// CLOCK_MONOTONIC microseconds at which this audio is heard.
    pub time_us: i64,
    pub peak: [f32; 2],
    pub rms: [f32; 2],
    /// 0..1 per band, bass first. None until the FFT window has filled.
    pub spectrum: Option<[f32; BANDS]>,
}

/// 0..1, lifted a little so quiet passages still show.
pub fn level(amplitude: f32) -> f32 {
    amplitude.max(0.0).powf(0.6).min(1.0)
}

pub struct Analyzer {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    edges: Vec<usize>,
    mono: VecDeque<f32>,
    input: Vec<f32>,
    output: Vec<Complex32>,
    scratch: Vec<Complex32>,
}

impl Analyzer {
    pub fn new(rate: u32) -> Analyzer {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        let window = (0..FFT_SIZE)
            .map(|i| {
                let x = std::f32::consts::TAU * i as f32 / (FFT_SIZE - 1) as f32;
                0.5 - 0.5 * x.cos()
            })
            .collect();
        // Band edges: geometric from 40 Hz to 11 kHz, as FFT bin indices.
        let bins = FFT_SIZE / 2 + 1;
        let bin_hz = rate as f32 / FFT_SIZE as f32;
        let (lo, hi) = (40f32, 11000f32);
        let mut edges: Vec<usize> = (0..=BANDS)
            .map(|i| {
                let hz = lo * (hi / lo).powf(i as f32 / BANDS as f32);
                ((hz / bin_hz).ceil() as usize).min(bins - 1)
            })
            .collect();
        // Every band gets at least one bin (low bands are narrower than a bin).
        for i in 1..edges.len() {
            if edges[i] <= edges[i - 1] {
                edges[i] = edges[i - 1] + 1;
            }
        }
        let input = fft.make_input_vec();
        let output = fft.make_output_vec();
        let scratch = fft.make_scratch_vec();
        Analyzer {
            fft,
            window,
            edges,
            mono: VecDeque::with_capacity(FFT_SIZE),
            input,
            output,
            scratch,
        }
    }

    /// Analyses one block of interleaved stereo audio heard at `time_us`.
    pub fn analyse(&mut self, stereo: &[f32], time_us: i64) -> Frame {
        let mut peak = [0f32; 2];
        let mut sq = [0f64; 2];
        let frames = stereo.len() / 2;
        for f in stereo.chunks_exact(2) {
            for c in 0..2 {
                peak[c] = peak[c].max(f[c].abs());
                sq[c] += (f[c] as f64) * (f[c] as f64);
            }
            if self.mono.len() == FFT_SIZE {
                self.mono.pop_front();
            }
            self.mono.push_back(0.5 * (f[0] + f[1]));
        }
        let n = frames.max(1) as f64;
        let rms = [(sq[0] / n).sqrt() as f32, (sq[1] / n).sqrt() as f32];
        let spectrum = (self.mono.len() == FFT_SIZE).then(|| self.spectrum());
        Frame {
            time_us,
            peak: [level(peak[0]), level(peak[1])],
            rms: [level(rms[0]), level(rms[1])],
            spectrum,
        }
    }

    fn spectrum(&mut self) -> [f32; BANDS] {
        for (i, (s, w)) in self.mono.iter().zip(&self.window).enumerate() {
            self.input[i] = s * w;
        }
        let _ = self
            .fft
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch);
        let scale = 1.0 / (FFT_SIZE as f32 / 4.0);
        let mut out = [0f32; BANDS];
        for (b, slot) in out.iter_mut().enumerate() {
            let (a, z) = (self.edges[b], self.edges[b + 1].max(self.edges[b] + 1));
            let mag = self.output[a..z.min(self.output.len())]
                .iter()
                .map(|c| c.norm() * scale)
                .fold(0f32, f32::max);
            let db = 20.0 * mag.max(1e-6).log10();
            *slot = ((db + 66.0) / 60.0).clamp(0.0, 1.0);
        }
        out
    }
}

/// Frames waiting to be shown, oldest first. Shared between the audio
/// thread (which pushes) and the UI (which reads what is audible by now).
#[derive(Default)]
pub struct FrameLog {
    frames: VecDeque<Frame>,
}

impl FrameLog {
    pub fn push(&mut self, f: Frame) {
        let cutoff = f.time_us - HISTORY_US;
        while self.frames.front().is_some_and(|o| o.time_us < cutoff) {
            self.frames.pop_front();
        }
        // A flush can make time step back; drop frames that won't be heard.
        while self.frames.back().is_some_and(|o| o.time_us > f.time_us) {
            self.frames.pop_back();
        }
        self.frames.push_back(f);
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }

    /// The newest frame already heard at `now_us`.
    pub fn latest(&self, now_us: i64) -> Option<&Frame> {
        self.frames.iter().rev().find(|f| f.time_us <= now_us)
    }

    /// Frames heard between `from_us` and `now_us`, oldest first.
    pub fn range(&self, from_us: i64, now_us: i64) -> impl Iterator<Item = &Frame> {
        self.frames
            .iter()
            .filter(move |f| f.time_us >= from_us && f.time_us <= now_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_lands_in_its_band() {
        let rate = 48000;
        let mut a = Analyzer::new(rate);
        // 1 kHz at -6 dBFS for 4096 frames.
        let buf: Vec<f32> = (0..4096)
            .flat_map(|i| {
                let v = 0.5 * (std::f32::consts::TAU * 1000.0 * i as f32 / rate as f32).sin();
                [v, v]
            })
            .collect();
        let f = a.analyse(&buf, 0);
        let s = f.spectrum.unwrap();
        let loudest = (0..BANDS).max_by(|&x, &y| s[x].total_cmp(&s[y])).unwrap();
        // Band containing 1 kHz: 40 * (11000/40)^(i/40) <= 1000.
        let expect = ((1000f32 / 40.0).ln() / (11000f32 / 40.0).ln() * BANDS as f32) as usize;
        assert!((loudest as i32 - expect as i32).abs() <= 1, "{loudest} vs {expect}");
        assert!(s[loudest] > 0.8);
        assert!(s[0] < 0.2, "bass band should be quiet: {}", s[0]);
        assert!(f.peak[0] > 0.6);
    }

    #[test]
    fn frame_log_shows_only_heard_frames() {
        let mut log = FrameLog::default();
        for t in [100, 200, 300] {
            log.push(Frame { time_us: t, peak: [0.0; 2], rms: [0.0; 2], spectrum: None });
        }
        assert_eq!(log.latest(250).unwrap().time_us, 200);
        assert!(log.latest(50).is_none());
        log.push(Frame { time_us: 150, peak: [0.0; 2], rms: [0.0; 2], spectrum: None });
        assert_eq!(log.latest(1000).unwrap().time_us, 150);
    }
}
