//! A tiny script runner for testing the UI without a person at the keyboard.
//!
//! MUZIK_SCRIPT="wait 2; section albums; album 0; shot /tmp/a.png; quit"
//! Commands: wait SECONDS · section NAME · album N · artist N · back ·
//! play-song N · play-url URL · pause · resume · next · seek SECONDS ·
//! graph spectrum|levels · search TEXT · bookmark · prefs · close-dialog ·
//! shot FILE.png · quit
//! Playlists: playlist-new NAME · select-songs N,N… · songs-menu N ·
//! add-to NAME (what the last menu offered) · album-add N NAME ·
//! playlist N · pl-rename · pl-delete · pl-move FROM TO · pl-remove N · pl-play N · queue-save ·
//! respond ID (answers the open alert dialog) · action NAME
//! shuffle on|off · repeat off|all|one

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
                    for nav in [&app.pages.albums_nav, &app.pages.artists_nav, &app.pages.playlists.nav] {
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
                "shuffle" => app.set_shuffle(arg == "on"),
                "repeat" => app.set_repeat(match arg {
                    "all" => crate::queue::Repeat::All,
                    "one" => crate::queue::Repeat::One,
                    _ => crate::queue::Repeat::Off,
                }),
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
                "playlist-new" => {
                    super::playlists::create(&app, arg, &[], true);
                }
                "select-songs" => {
                    app.select_section("songs");
                    if let Some(sel) = app.pages.songs_view.model().and_downcast::<gtk::MultiSelection>() {
                        sel.unselect_all();
                        for n in arg.split(',').filter_map(|n| n.trim().parse::<u32>().ok()) {
                            sel.select_item(n, false);
                        }
                    }
                }
                "songs-menu" => {
                    app.select_section("songs");
                    let n: u32 = arg.parse().unwrap_or(0);
                    let view = app.pages.songs_view.clone().upcast::<gtk::Widget>();
                    if let Some(f) = app.pages.songs_context.borrow().as_ref() {
                        f(&view, 120.0, 40.0 + 20.0 * n as f64, n);
                    }
                }
                "add-to" => {
                    let id = app.library.borrow().playlists().into_iter().find(|p| p.name == arg).map(|p| p.id);
                    match id {
                        Some(id) => {
                            let _ = app.window.application().map(|g| g.activate_action("playlist-add", Some(&id.to_variant())));
                        }
                        None => log::warn!("script: no playlist {arg}"),
                    }
                }
                "album-add" => {
                    let (n, name) = arg.split_once(' ').unwrap_or((arg, ""));
                    if let Some(o) = app.pages.albums_store.item(n.parse().unwrap_or(0)).and_downcast::<glib::BoxedAnyObject>() {
                        let tracks = o.borrow::<Rc<crate::library::Album>>().tracks.clone();
                        app.set_adding(super::playlists::track_entries(&tracks));
                    }
                    let id = app.library.borrow().playlists().into_iter().find(|p| p.name == name).map(|p| p.id);
                    if let Some(id) = id {
                        let _ = app.window.application().map(|g| g.activate_action("playlist-add", Some(&id.to_variant())));
                    }
                }
                "playlist" => {
                    app.select_section("playlists");
                    app.pages.playlists.nav.pop_to_tag("playlists");
                    let lists = app.library.borrow().playlists();
                    if let Some(p) = lists.get(arg.parse::<usize>().unwrap_or(0)) {
                        super::playlists::open(&app, p.id);
                    }
                }
                "pl-rename" | "pl-delete" => {
                    if let Some(id) = app.playlist_view.borrow().as_ref().map(|v| v.id) {
                        if name == "pl-rename" {
                            super::playlists::rename(&app, id);
                        } else {
                            super::playlists::delete(&app, id);
                        }
                    }
                }
                "pl-move" | "pl-remove" | "pl-play" => {
                    let id = app.playlist_view.borrow().as_ref().map(|v| v.id);
                    let nums: Vec<usize> = arg.split_whitespace().filter_map(|n| n.parse().ok()).collect();
                    match (id, name, nums.as_slice()) {
                        (Some(id), "pl-move", [from, to]) => super::playlists::move_entry(&app, id, *from, *to),
                        (Some(id), "pl-remove", [n]) => super::playlists::remove_entry(&app, id, *n),
                        (Some(id), "pl-play", [n]) => super::playlists::play_from(&app, id, *n, false),
                        _ => log::warn!("script: {cmd}: no playlist open or bad arguments"),
                    }
                }
                "queue-save" => app.pages.queue_save.emit_clicked(),
                "respond" => {
                    if let Some(d) = app.window.visible_dialog().and_downcast::<adw::AlertDialog>() {
                        d.emit_by_name::<()>("response", &[&arg]);
                        d.close();
                    }
                }
                "action" => {
                    let _ = app.window.application().map(|g| g.activate_action(arg, None));
                }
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
