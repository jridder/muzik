//! A tiny script runner for testing the UI without a person at the keyboard.
//!
//! MUZIK_SCRIPT="wait 2; section albums; album 0; shot /tmp/a.png; quit"
//! Commands: wait SECONDS · section NAME · album N · artist N · back ·
//! play-song N · play-url URL · pause · resume · next · seek SECONDS ·
//! graph spectrum|levels · search TEXT · bookmark · prefs · close-dialog ·
//! shot FILE.png · quit

use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{glib, graphene};

use super::{App, graph};

pub fn run(app: &Rc<App>, script: &str) {
    let cmds: Vec<String> = script.split(';').map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
    let app = app.clone();
    glib::spawn_future_local(async move {
        // Let the window map first.
        glib::timeout_future(Duration::from_millis(500)).await;
        for cmd in cmds {
            let (name, arg) = cmd.split_once(' ').map_or((cmd.as_str(), ""), |(a, b)| (a, b.trim()));
            log::info!("script: {cmd}");
            match name {
                "wait" => {
                    let secs: f64 = arg.parse().unwrap_or(1.0);
                    glib::timeout_future(Duration::from_millis((secs * 1000.0) as u64)).await;
                }
                "section" => app.select_section(arg),
                "album" => {
                    app.select_section("albums");
                    app.pages.albums_grid.emit_by_name::<()>("activate", &[&arg.parse::<u32>().unwrap_or(0)]);
                }
                "artist" => {
                    app.select_section("artists");
                    app.pages.artists_list.emit_by_name::<()>("activate", &[&arg.parse::<u32>().unwrap_or(0)]);
                }
                "back" => {
                    for nav in [&app.pages.albums_nav, &app.pages.artists_nav] {
                        nav.pop();
                    }
                }
                "play-song" => {
                    app.select_section("songs");
                    app.pages.songs_view.emit_by_name::<()>("activate", &[&arg.parse::<u32>().unwrap_or(0)]);
                }
                "play-url" => {
                    app.select_section("streams");
                    app.pages.stream_url.set_text(arg);
                    app.pages.stream_url.emit_by_name::<()>("apply", &[]);
                }
                "pause" => app.engine.set_paused(true),
                "resume" => app.engine.set_paused(false),
                "next" => app.skip(1),
                "seek" => app.seek_to((arg.parse::<f64>().unwrap_or(0.0) * 1e6) as i64),
                "graph" => app.np.graph.set_mode(if arg == "levels" { graph::Mode::Levels } else { graph::Mode::Spectrum }),
                "search" => {
                    app.select_section("songs");
                    app.pages.songs_search.set_text(arg);
                }
                "bookmark" => app.toggle_bookmark(),
                "prefs" => super::dialogs::preferences(&app),
                "close-dialog" => {
                    if let Some(d) = app.window.visible_dialog() {
                        d.close();
                    }
                }
                "shot" => screenshot(&app.window, arg),
                "quit" => {
                    app.window.close();
                    break;
                }
                _ => log::warn!("script: unknown command {cmd}"),
            }
            glib::timeout_future(Duration::from_millis(150)).await;
        }
    });
}

/// Saves what the window shows as a PNG. (Painting the window itself draws
/// nothing; its content is painted over the window background instead.)
fn screenshot(window: &adw::ApplicationWindow, path: &str) {
    let (w, h) = (window.width() as f32, window.height() as f32);
    let snap = gtk::Snapshot::new();
    let dark = adw::StyleManager::default().is_dark();
    let bg = if dark { gtk::gdk::RGBA::new(0.13, 0.13, 0.15, 1.0) } else { gtk::gdk::RGBA::new(0.98, 0.98, 0.98, 1.0) };
    snap.append_color(&bg, &graphene::Rect::new(0.0, 0.0, w, h));
    let draw = |w: &gtk::Widget| {
        if let Some(parent) = w.parent() {
            parent.snapshot_child(w, &snap);
        }
    };
    if let Some(content) = window.content() {
        draw(&content);
    }
    // Dialogs are drawn on top of the content.
    if let Some(d) = window.visible_dialog() {
        draw(d.upcast_ref());
    }
    let Some(node) = snap.to_node() else { return };
    let Some(renderer) = window.renderer() else { return };
    let tex = renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, w, h)));
    match tex.save_to_png(path) {
        Ok(()) => log::info!("screenshot saved to {path}"),
        Err(e) => log::warn!("screenshot failed: {e}"),
    }
}
