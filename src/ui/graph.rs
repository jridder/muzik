//! The Now Playing graph, ported from Roomcast's `FeedView`.
//!
//! Two views of the audio that is being heard right now: spectrum bars
//! (sound by pitch, bass on the left; bars rise at once and fall slowly) and
//! a scrolling history of left/right levels (peaks faint, loudness solid).
//! Click to switch. Drawn with GTK render nodes on every frame.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

use crate::engine::analyzer::{BANDS, FrameLog};
use crate::engine::output::monotonic_us;

const HISTORY_US: i64 = 8_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    Spectrum,
    Levels,
}

pub type Source = Rc<dyn Fn(&mut dyn FnMut(&FrameLog))>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Graph {
        pub source: RefCell<Option<Source>>,
        pub bars: RefCell<Vec<f32>>,
        pub mode: Cell<Mode>,
        pub on_mode: RefCell<Option<Box<dyn Fn(Mode)>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Graph {
        const NAME: &'static str = "MuzikGraph";
        type Type = super::Graph;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("muzik-graph");
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for Graph {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(true);
            obj.add_tick_callback(|w, _| {
                w.queue_draw();
                glib::ControlFlow::Continue
            });
            let click = gtk::GestureClick::new();
            let weak = obj.downgrade();
            click.connect_released(move |_, _, _, _| {
                if let Some(g) = weak.upgrade() {
                    let next = match g.mode() {
                        Mode::Spectrum => Mode::Levels,
                        Mode::Levels => Mode::Spectrum,
                    };
                    g.set_mode(next);
                    if let Some(f) = g.imp().on_mode.borrow().as_ref() {
                        f(next);
                    }
                }
            });
            obj.add_controller(click);
            obj.update_tooltip();
        }
    }

    impl WidgetImpl for Graph {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let Some(source) = self.source.borrow().clone() else { return };
            let accent = adw::StyleManager::default().accent_color_rgba();
            let fg = obj.color();
            let now = monotonic_us();
            let mode = self.mode.get();
            source(&mut |log: &FrameLog| match mode {
                Mode::Spectrum => self.draw_spectrum(snapshot, log, now, w, h, &accent),
                Mode::Levels => draw_levels(snapshot, log, now, w, h, &accent, &fg),
            });
        }
    }

    impl Graph {
        fn draw_spectrum(
            &self,
            snapshot: &gtk::Snapshot,
            log: &FrameLog,
            now: i64,
            w: f32,
            h: f32,
            accent: &gdk::RGBA,
        ) {
            let latest = log
                .latest(now)
                .filter(|f| now - f.time_us < 500_000)
                .and_then(|f| f.spectrum);
            let mut bars = self.bars.borrow_mut();
            bars.resize(BANDS, 0.0);
            for i in 0..BANDS {
                let target = latest.map_or(0.0, |s| s[i]);
                bars[i] = if target > bars[i] { target } else { target.max(bars[i] - 0.03) };
            }
            let gap = 2.0;
            let bw = (w - gap * (BANDS as f32 - 1.0)) / BANDS as f32;
            for (i, &v) in bars.iter().enumerate() {
                let bh = (v * h).max(1.5);
                snapshot.append_color(
                    &with_alpha(accent, 0.35 + 0.65 * v),
                    &graphene::Rect::new(i as f32 * (bw + gap), h - bh, bw, bh),
                );
            }
        }
    }

    fn draw_levels(
        snapshot: &gtk::Snapshot,
        log: &FrameLog,
        now: i64,
        w: f32,
        h: f32,
        accent: &gdk::RGBA,
        fg: &gdk::RGBA,
    ) {
        let mid = h / 2.0;
        snapshot.append_color(&with_alpha(fg, 0.15), &graphene::Rect::new(0.0, mid - 0.5, w, 1.0));
        let visible: Vec<_> = log.range(now - HISTORY_US, now).collect();
        if visible.len() < 2 {
            return;
        }
        let half = h / 2.0 - 1.0;
        let x = |t: i64| w - (now - t) as f32 / HISTORY_US as f32 * w;
        // Peaks faint, RMS (loudness) solid on top.
        for (peak, alpha) in [(true, 0.4f32), (false, 0.95)] {
            let level = |f: &crate::engine::analyzer::Frame, c: usize| if peak { f.peak[c] } else { f.rms[c] };
            let b = gsk::PathBuilder::new();
            b.move_to(x(visible[0].time_us), mid);
            for f in &visible {
                b.line_to(x(f.time_us), mid - level(f, 0) * half);
            }
            b.line_to(x(visible[visible.len() - 1].time_us), mid);
            for f in visible.iter().rev() {
                b.line_to(x(f.time_us), mid + level(f, 1) * half);
            }
            b.close();
            snapshot.append_fill(&b.to_path(), gsk::FillRule::Winding, &with_alpha(accent, alpha));
        }
    }

    pub fn with_alpha(c: &gdk::RGBA, a: f32) -> gdk::RGBA {
        gdk::RGBA::new(c.red(), c.green(), c.blue(), a)
    }
}

glib::wrapper! {
    pub struct Graph(ObjectSubclass<imp::Graph>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Graph {
    pub fn new(source: Source) -> Graph {
        let g: Graph = glib::Object::new();
        g.imp().source.replace(Some(source));
        g
    }

    pub fn mode(&self) -> Mode {
        self.imp().mode.get()
    }

    pub fn set_mode(&self, m: Mode) {
        self.imp().mode.set(m);
        self.update_tooltip();
    }

    pub fn connect_mode_changed(&self, f: impl Fn(Mode) + 'static) {
        self.imp().on_mode.replace(Some(Box::new(f)));
    }

    fn update_tooltip(&self) {
        self.set_tooltip_text(Some(match self.mode() {
            Mode::Spectrum => "Sound by pitch, bass on the left. Click for levels",
            Mode::Levels => "Left/right levels for the last few seconds. Click for the spectrum",
        }));
    }
}
