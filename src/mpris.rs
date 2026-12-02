//! MPRIS: lets GNOME Shell, media keys and other apps see and control Muzik.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use gtk::glib;
use mpris_server::{LoopStatus, Metadata, PlaybackStatus, Player, Time, TrackId};

use crate::queue::Item;
use crate::ui::App;

/// What was last told to the bus, to only send changes.
#[derive(Default, PartialEq, Clone)]
struct Shown {
    status: Option<String>,
    track: Option<(String, String, String, Option<i64>, Option<String>)>,
    can_seek: bool,
    can_next: bool,
    can_prev: bool,
}

pub struct Mpris {
    player: Rc<Player>,
    shown: RefCell<Shown>,
}

pub fn start(app: &Rc<App>) {
    let weak = Rc::downgrade(app);
    glib::spawn_future_local(async move {
        let player = match Player::builder(crate::APP_ID)
            .identity("Muzik")
            .desktop_entry(crate::APP_ID)
            .can_raise(true)
            .can_quit(true)
            .can_play(true)
            .can_pause(true)
            .can_control(true)
            .can_seek(false)
            .loop_status(LoopStatus::None)
            .supported_uri_schemes(["file", "http", "https"])
            .build()
            .await
        {
            Ok(p) => Rc::new(p),
            Err(e) => {
                log::warn!("MPRIS unavailable: {e}");
                return;
            }
        };
        wire(&player, &weak);
        glib::spawn_future_local(player.run());
        if let Some(app) = weak.upgrade() {
            app.mpris.replace(Some(Rc::new(Mpris { player, shown: Default::default() })));
        }
    });
}

fn wire(player: &Player, app: &Weak<App>) {
    let with = |f: fn(&Rc<App>)| {
        let app = app.clone();
        move |_: &Player| {
            if let Some(a) = app.upgrade() {
                f(&a)
            }
        }
    };
    player.connect_play_pause(with(|a| a.toggle_play()));
    player.connect_play(with(|a| {
        if !a.is_playing() {
            a.toggle_play()
        }
    }));
    player.connect_pause(with(|a| {
        if a.is_playing() {
            a.toggle_play()
        }
    }));
    player.connect_stop(with(|a| a.stop()));
    player.connect_next(with(|a| a.skip(1)));
    player.connect_previous(with(|a| a.previous()));
    player.connect_raise(with(|a| gtk::prelude::GtkWindowExt::present(&a.window)));
    player.connect_quit(with(|a| gtk::prelude::GtkWindowExt::close(&a.window)));
    let a = app.clone();
    player.connect_seek(move |_, offset| {
        if let Some(a) = a.upgrade()
            && let Some(t) = a.position_us()
        {
            a.seek_to((t + offset.as_micros()).max(0));
        }
    });
    let a = app.clone();
    player.connect_set_position(move |_, _, pos| {
        if let Some(a) = a.upgrade() {
            a.seek_to(pos.as_micros());
        }
    });
}

impl Mpris {
    /// Brings the bus up to date (called a few times a second).
    pub fn update(
        &self,
        playing: bool,
        item: Option<&Rc<Item>>,
        index: Option<usize>,
        queue_len: usize,
        position_us: Option<i64>,
        length_us: Option<i64>,
    ) {
        self.player.set_position(Time::from_micros(position_us.unwrap_or(0)));
        let status = match (item, playing) {
            (None, _) => PlaybackStatus::Stopped,
            (Some(_), true) => PlaybackStatus::Playing,
            (Some(_), false) => PlaybackStatus::Paused,
        };
        let track = item.map(|i| {
            let (artist, album) = match &i.source {
                crate::queue::Source::Track(t) => (t.artist.clone(), t.album.clone()),
                crate::queue::Source::Stream { .. } => (i.subtitle(), String::new()),
            };
            let art = i.art().map(|p| format!("file://{}", p.display()));
            (i.title(), artist, album, length_us, art)
        });
        let new = Shown {
            status: Some(format!("{status:?}")),
            track,
            can_seek: length_us.is_some(),
            can_next: index.is_some_and(|i| i + 1 < queue_len),
            can_prev: index.is_some(),
        };
        let old = self.shown.replace(new.clone());
        if old == new {
            return;
        }
        let player = self.player.clone();
        glib::spawn_future_local(async move {
            let r = async {
                if old.track != new.track {
                    let mut m = Metadata::builder();
                    if let Some((title, artist, album, len, art)) = &new.track {
                        m = m
                            .trackid(TrackId::try_from(format!("/io/github/jridder/Muzik/track/{}", index.unwrap_or(0))).unwrap_or(TrackId::NO_TRACK))
                            .title(title.clone())
                            .artist([artist.clone()])
                            .album(album.clone());
                        if let Some(l) = len {
                            m = m.length(Time::from_micros(*l));
                        }
                        if let Some(a) = art {
                            m = m.art_url(a.clone());
                        }
                    }
                    player.set_metadata(m.build()).await?;
                }
                if old.status != new.status {
                    player.set_playback_status(status).await?;
                }
                if old.can_seek != new.can_seek {
                    player.set_can_seek(new.can_seek).await?;
                }
                if old.can_next != new.can_next {
                    player.set_can_go_next(new.can_next).await?;
                }
                if old.can_prev != new.can_prev {
                    player.set_can_go_previous(new.can_prev).await?;
                }
                Ok::<_, mpris_server::zbus::Error>(())
            }
            .await;
            if let Err(e) = r {
                log::debug!("MPRIS update failed: {e}");
            }
        });
    }

    pub fn seeked(&self, us: i64) {
        let player = self.player.clone();
        glib::spawn_future_local(async move {
            let _ = player.seeked(Time::from_micros(us)).await;
        });
    }
}
