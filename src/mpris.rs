//! MPRIS: lets GNOME Shell, media keys and other apps see and control Muzik.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use gtk::glib;
use mpris_server::{LoopStatus, Metadata, PlaybackStatus, Player, Time, TrackId};

use crate::queue::Repeat;
use crate::ui::{self, App};

/// What was last told to the bus, to only send changes.
#[derive(Default, PartialEq, Clone)]
struct Shown {
    status: Option<String>,
    track: Option<(String, String, String, Option<i64>, Option<String>)>,
    can_seek: bool,
    can_next: bool,
    can_prev: bool,
    shuffle: bool,
    repeat: Repeat,
}

/// What Muzik is doing, for [`Mpris::update`].
pub struct State<'a> {
    pub playing: bool,
    pub item: Option<&'a ui::Shown>,
    pub index: Option<usize>,
    pub can_next: bool,
    pub position_us: Option<i64>,
    pub length_us: Option<i64>,
    pub shuffle: bool,
    pub repeat: Repeat,
}

fn loop_status(r: Repeat) -> LoopStatus {
    match r {
        Repeat::Off => LoopStatus::None,
        Repeat::All => LoopStatus::Playlist,
        Repeat::One => LoopStatus::Track,
    }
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
    player.connect_set_shuffle(move |_, on| {
        if let Some(a) = a.upgrade() {
            a.set_shuffle(on);
        }
    });
    let a = app.clone();
    player.connect_set_loop_status(move |_, l| {
        if let Some(a) = a.upgrade() {
            a.set_repeat(match l {
                LoopStatus::None => Repeat::Off,
                LoopStatus::Playlist => Repeat::All,
                LoopStatus::Track => Repeat::One,
            });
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
    pub fn update(&self, st: State) {
        let State { playing, item, index, can_next, position_us, length_us, shuffle, repeat } = st;
        self.player.set_position(Time::from_micros(position_us.unwrap_or(0)));
        let status = match (item, playing) {
            (None, _) => PlaybackStatus::Stopped,
            (Some(_), true) => PlaybackStatus::Playing,
            (Some(_), false) => PlaybackStatus::Paused,
        };
        let track = item.map(|i| {
            let art = i.art.as_ref().and_then(|p| url::Url::from_file_path(p).ok()).map(String::from);
            (i.title.clone(), i.artist.clone(), i.album.clone(), length_us, art)
        });
        let new = Shown {
            status: Some(format!("{status:?}")),
            track,
            can_seek: length_us.is_some(),
            can_next,
            can_prev: index.is_some(),
            shuffle,
            repeat,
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
                if player.shuffle() != new.shuffle {
                    player.set_shuffle(new.shuffle).await?;
                }
                if player.loop_status() != loop_status(new.repeat) {
                    player.set_loop_status(loop_status(new.repeat)).await?;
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
