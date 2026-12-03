mod covers;
mod engine;
mod library;
mod mpris;
mod queue;
mod radio;
mod settings;
mod ui;

pub const APP_ID: &str = "io.github.jridder.Muzik";

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("muzik=info")).init();
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--play") {
        headless_play(&args[2..]);
        return;
    }
    ui::run();
}

/// Development aid: plays files or URLs back to back without a window,
/// printing what is heard. `muzik --play FILE|URL...`
fn headless_play(items: &[String]) {
    let (tx, rx) = async_channel::unbounded();
    let engine = engine::Engine::new(tx).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    let media: Vec<engine::Media> = items
        .iter()
        .map(|s| {
            if s.contains("://") {
                engine::Media::from_location(s)
            } else {
                engine::Media::from_path(std::path::Path::new(s))
            }
            .expect("media")
        })
        .collect();
    engine.play(&media[0]);
    let mut queued = 1;
    let start = std::time::Instant::now();
    let mut last_print = std::time::Instant::now();
    let mut last_heard = 0;
    let mut ended = false;
    let mut ended_at = None;
    loop {
        while let Ok(ev) = rx.try_recv() {
            match &ev {
                engine::EngineEvent::Decoding { generation, media: m } => {
                    println!("{:>6.2}s decoding #{generation} {}", start.elapsed().as_secs_f32(), m.mrl());
                    // Keep the next one queued for gapless playback.
                    if let Some(i) = media.iter().position(|x| x.same(m)) {
                        queued = i + 1;
                        engine.set_next(media.get(queued));
                    }
                }
                engine::EngineEvent::State(engine::State::Stopped) => ended = true,
                engine::EngineEvent::Meta(m) => {
                    if let Some(np) = m.meta(engine::Meta::NowPlaying) {
                        println!("{:>6.2}s now playing: {np}", start.elapsed().as_secs_f32());
                    }
                }
                e => println!("{:>6.2}s {e:?}", start.elapsed().as_secs_f32()),
            }
        }
        if let Some(h) = engine.heard() {
            if h.generation != last_heard {
                println!(
                    "{:>6.2}s HEARD #{} {}",
                    start.elapsed().as_secs_f32(),
                    h.generation,
                    h.media.meta(engine::Meta::Title).unwrap_or_default()
                );
                last_heard = h.generation;
            }
            if last_print.elapsed().as_millis() >= 1000 {
                let band = engine
                    .frames()
                    .lock()
                    .unwrap()
                    .latest(engine::output::monotonic_us())
                    .and_then(|f| f.spectrum)
                    .map(|s| {
                        let (i, v) = s.iter().enumerate().fold((0, 0f32), |a, (i, &v)| if v > a.1 { (i, v) } else { a });
                        format!("loudest band {i} ({v:.2})")
                    })
                    .unwrap_or_default();
                println!(
                    "{:>6.2}s   at {:.2}s {band}",
                    start.elapsed().as_secs_f32(),
                    h.time_us.unwrap_or(-1) as f64 / 1e6
                );
                last_print = std::time::Instant::now();
            }
        }
        if ended {
            // Let the queued tail play out.
            let t = *ended_at.get_or_insert_with(std::time::Instant::now);
            if t.elapsed().as_secs() >= 3 {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = queued;
}
