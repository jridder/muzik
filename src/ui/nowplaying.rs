//! The bar along the bottom of the window: the graph, what is playing,
//! the transport controls, the position and the volume.

use std::cell::Cell;

use adw::prelude::*;
use gtk::pango;

use super::graph::Graph;
use crate::queue::Repeat;

pub struct NowPlaying {
    pub root: gtk::Box,
    pub graph: Graph,
    pub art: gtk::Image,
    pub title: gtk::Label,
    pub subtitle: gtk::Label,
    pub prev: gtk::Button,
    pub play: gtk::Button,
    pub next: gtk::Button,
    pub shuffle: gtk::ToggleButton,
    pub repeat: gtk::ToggleButton,
    pub position: gtk::Scale,
    pub elapsed: gtk::Label,
    pub length: gtk::Label,
    pub bookmark: gtk::Button,
    /// "Add to Playlist" for what is playing (made by the app).
    pub add: std::cell::RefCell<Option<gtk::MenuButton>>,
    pub volume: gtk::Scale,
    pub volume_icon: gtk::Image,
    /// Clock time (µs) until which ticks leave the slider alone (after a seek).
    pub seek_hold_until: Cell<i64>,
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(icon);
    b.set_tooltip_text(Some(tooltip));
    b.add_css_class("flat");
    b.add_css_class("circular");
    b.set_valign(gtk::Align::Center);
    b
}

pub fn format_time(us: i64) -> String {
    let s = (us.max(0) / 1_000_000) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl NowPlaying {
    pub fn new(graph: Graph) -> NowPlaying {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("now-playing");

        graph.set_size_request(-1, 64);
        graph.add_css_class("graph");
        root.append(&graph);

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.set_margin_start(12);
        row.set_margin_end(12);
        row.set_margin_top(6);
        row.set_margin_bottom(8);

        let art = gtk::Image::new();
        row.append(&art);

        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_valign(gtk::Align::Center);
        text.set_size_request(200, -1);
        let title = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .label("Not Playing")
            .build();
        let subtitle = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption"])
            .build();
        text.append(&title);
        text.append(&subtitle);
        row.append(&text);

        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        controls.set_valign(gtk::Align::Center);
        let prev = icon_button("media-skip-backward-symbolic", "Previous");
        let play = icon_button("media-playback-start-symbolic", "Play");
        play.remove_css_class("flat");
        play.add_css_class("suggested-action");
        play.add_css_class("play-button");
        let next = icon_button("media-skip-forward-symbolic", "Next");
        let toggle = |icon: &str, tip: &str| {
            gtk::ToggleButton::builder()
                .icon_name(icon)
                .tooltip_text(tip)
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build()
        };
        let shuffle = toggle("media-playlist-shuffle-symbolic", "Shuffle");
        shuffle.update_property(&[gtk::accessible::Property::Label("Shuffle")]);
        let repeat = toggle("media-playlist-repeat-symbolic", "Repeat: Off");
        controls.append(&shuffle);
        controls.append(&prev);
        controls.append(&play);
        controls.append(&next);
        controls.append(&repeat);
        row.append(&controls);

        let elapsed = gtk::Label::builder().css_classes(["numeric", "caption"]).label("").build();
        elapsed.set_width_chars(5);
        elapsed.set_xalign(1.0);
        let position = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
        position.set_draw_value(false);
        position.set_hexpand(true);
        // Keeps the controls in place when the slider is hidden for streams.
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        position.bind_property("visible", &spacer, "visible").invert_boolean().sync_create().build();
        position.set_valign(gtk::Align::Center);
        position.set_sensitive(false);
        let length = gtk::Label::builder().css_classes(["numeric", "caption"]).label("").build();
        length.set_width_chars(5);
        length.set_xalign(0.0);
        row.append(&elapsed);
        row.append(&position);
        row.append(&length);
        row.append(&spacer);

        let bookmark = icon_button("non-starred-symbolic", "Bookmark this stream");
        bookmark.set_visible(false);
        row.append(&bookmark);

        let vol = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        vol.set_valign(gtk::Align::Center);
        let volume_icon = gtk::Image::from_icon_name("audio-volume-high-symbolic");
        let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.02);
        volume.set_draw_value(false);
        volume.set_size_request(110, -1);
        volume.set_tooltip_text(Some("Volume"));
        vol.append(&volume_icon);
        vol.append(&volume);
        row.append(&vol);

        root.append(&row);

        NowPlaying {
            root,
            graph,
            art,
            title,
            subtitle,
            prev,
            play,
            next,
            shuffle,
            repeat,
            position,
            elapsed,
            length,
            bookmark,
            add: Default::default(),
            volume,
            volume_icon,
            seek_hold_until: Cell::new(0),
        }
    }

    pub fn set_playing(&self, playing: bool) {
        let (icon, tip) = if playing {
            ("media-playback-pause-symbolic", "Pause")
        } else {
            ("media-playback-start-symbolic", "Play")
        };
        self.play.set_icon_name(icon);
        self.play.set_tooltip_text(Some(tip));
    }

    pub fn set_repeat(&self, r: Repeat) {
        let (icon, tip) = match r {
            Repeat::Off => ("media-playlist-repeat-symbolic", "Repeat: Off"),
            Repeat::All => ("media-playlist-repeat-symbolic", "Repeat: All"),
            Repeat::One => ("media-playlist-repeat-song-symbolic", "Repeat: This Song"),
        };
        self.repeat.set_icon_name(icon);
        self.repeat.set_tooltip_text(Some(tip));
        self.repeat.update_property(&[gtk::accessible::Property::Label(tip)]);
        // Clicking toggles the button itself; it shows the mode instead.
        self.repeat.set_active(r != Repeat::Off);
    }

    pub fn set_volume_icon(&self, v: f64) {
        self.volume_icon.set_icon_name(Some(match v {
            v if v <= 0.0 => "audio-volume-muted-symbolic",
            v if v < 0.34 => "audio-volume-low-symbolic",
            v if v < 0.67 => "audio-volume-medium-symbolic",
            _ => "audio-volume-high-symbolic",
        }));
    }

    /// Position in µs and length (None for live streams).
    pub fn set_position(&self, now_us: i64, length_us: Option<i64>) {
        if crate::engine::output::monotonic_us() < self.seek_hold_until.get() {
            return;
        }
        self.elapsed.set_text(&format_time(now_us));
        match length_us {
            Some(len) if len > 0 => {
                self.position.set_visible(true);
                self.position.set_sensitive(true);
                self.position.set_range(0.0, len as f64 / 1e6);
                self.position.set_value(now_us as f64 / 1e6);
                self.length.set_text(&format_time(len));
            }
            _ => {
                // Live: no seeking, just how long it has been playing.
                self.position.set_visible(false);
                self.length.set_text("");
            }
        }
    }

    pub fn clear_position(&self) {
        self.elapsed.set_text("");
        self.length.set_text("");
        self.position.set_visible(true);
        self.position.set_sensitive(false);
        self.position.set_value(0.0);
    }
}
