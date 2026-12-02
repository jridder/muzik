//! Plays files through a silent sink and reports how far ahead of their
//! play date libVLC delivers audio. Makes no sound.
//! Usage: cargo run -p muzik-vlc --example probe -- FILE...
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;
use vlc::{AudioSink, Event, Instance, Media, Player};

fn now_us() -> i64 {
    let mut ts = libc_timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { clock_gettime(1, &mut ts) }; // CLOCK_MONOTONIC
    ts.tv_sec * 1_000_000 + ts.tv_nsec / 1000
}
#[repr(C)]
struct libc_timespec { tv_sec: i64, tv_nsec: i64 }
unsafe extern "C" { fn clock_gettime(clk: i32, ts: *mut libc_timespec) -> i32; }

struct Probe { log: Mutex<Vec<(i64, usize)>>, start: Instant }
impl AudioSink for Probe {
    fn setup(&self, rate: u32, ch: u32) -> Option<(u32, u32)> {
        println!("{:>6.0?} setup {rate} Hz {ch} ch", self.start.elapsed()); Some((rate, 2))
    }
    fn play(&self, s: &[f32], ch: u32, date: i64) {
        self.log.lock().unwrap().push((date - now_us(), s.len() / ch as usize));
    }
    fn pause(&self, _: i64) { println!("pause") }
    fn resume(&self, _: i64) { println!("resume") }
    fn flush(&self) { println!("{:>6.0?} flush", self.start.elapsed()) }
    fn drain(&self) { println!("{:>6.0?} drain", self.start.elapsed()) }
}

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    let inst = Instance::new(&["--no-video"]).expect("libvlc_new");
    println!("libVLC {}", vlc::version());
    let (tx, rx) = mpsc::channel();
    let start = Instant::now();
    let mut p = Player::new(&inst, move |e| { let _ = tx.send(e); }).unwrap();
    let probe = Arc::new(Probe { log: Mutex::new(vec![]), start });
    p.set_audio_sink(probe.clone());
    let media: Vec<Media> = files.iter().map(|f| Media::from_path(f.as_ref()).unwrap()).collect();
    p.set_media(Some(&media[0]));
    if media.len() > 1 { p.set_next_media(Some(&media[1])); }
    p.play();
    let mut next = 2;
    while let Ok(e) = rx.recv_timeout(std::time::Duration::from_secs(30)) {
        match &e {
            Event::Position(..) => continue,
            Event::MediaChanged(Some(m)) => {
                println!("{:>6.0?} now playing {:?} {:?}", start.elapsed(), m.meta(vlc::Meta::Title), m.duration_us());
                if next < media.len() { p.set_next_media(Some(&media[next])); next += 1; }
            }
            Event::State(vlc::State::Stopped) => { println!("{:>6.0?} stopped", start.elapsed()); break }
            _ => println!("{:>6.0?} {e:?}", start.elapsed()),
        }
    }
    let log = probe.log.lock().unwrap();
    let ahead: Vec<i64> = log.iter().map(|l| l.0 / 1000).collect();
    let frames: usize = log.iter().map(|l| l.1).sum();
    println!("{} blocks, {} frames; ms ahead: first {:?}, min {:?}, max {:?}, last {:?}",
        log.len(), frames, &ahead[..ahead.len().min(8)], ahead.iter().min(), ahead.iter().max(), ahead.last());
}
