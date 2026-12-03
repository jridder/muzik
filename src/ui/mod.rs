//! The Muzik window and the app state behind it.

mod art;
mod dialogs;
mod graph;
mod nowplaying;
mod pages;
mod playlists;
mod script;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::engine::{Engine, EngineEvent, State, StopReason};
use crate::covers::{self, Covers, Request};
use crate::library::{self, Cover, Entry, Library, Track};
use crate::queue::{Item, Queue, Repeat};
use crate::settings::{Dirs, Settings};
use nowplaying::NowPlaying;
use pages::Pages;

pub struct App {
    pub window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    pub engine: Engine,
    pub library: RefCell<Library>,
    dirs: Dirs,
    pub settings: RefCell<Settings>,
    pub queue: RefCell<Queue>,
    pub art: art::ArtCache,
    pub np: NowPlaying,
    pub pages: Pages,
    sidebar: gtk::ListBox,
    split: adw::NavigationSplitView,
    spinner: adw::Spinner,
    scanning: Cell<bool>,
    rescan_again: Cell<bool>,
    /// Queue index of what is being heard.
    pub heard_index: Cell<Option<usize>>,
    /// What the now-playing bar shows, to update it only on change.
    shown: RefCell<Shown>,
    covers: Covers,
    /// Online cover lookups done (from the library database), by key.
    cover_db: RefCell<HashMap<String, Cover>>,
    /// Lookups asked for in this run.
    cover_asked: RefCell<HashSet<String>>,
    pub queue_wired: Cell<bool>,
    /// Songs skipped in a row because they wouldn't play.
    failures: Cell<usize>,
    pub folders_changed: RefCell<Option<Rc<dyn Fn()>>>,
    pub mpris: RefCell<Option<Rc<crate::mpris::Mpris>>>,
    /// Library tracks by path (playlists keep paths).
    pub tracks_by_path: RefCell<HashMap<PathBuf, Rc<Track>>>,
    /// What an open "Add to Playlist" (or right-click) menu acts on.
    adding: RefCell<Vec<Entry>>,
    pub playlist_view: RefCell<Option<playlists::View>>,
}

/// What is playing, as shown in the now-playing bar and told to MPRIS.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Shown {
    pub title: String,
    pub subtitle: String,
    pub artist: String,
    pub album: String,
    pub art: Option<PathBuf>,
}

/// Misses are looked up again after this long (seconds).
const COVER_RETRY: i64 = 30 * 24 * 3600;

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

const CSS: &str = "
muzik-graph { margin: 6px 12px 0 12px; }
.album-art { border-radius: 8px; }
.album-art.placeholder { background: alpha(currentColor, 0.08); color: alpha(currentColor, 0.45); }
.album-grid > child { padding: 6px; border-radius: 12px; }
.album-tile { padding: 6px; }
.play-button { min-width: 40px; min-height: 40px; }
row.playing { font-weight: bold; }
image.drag-handle { color: alpha(currentColor, 0.55); }
row.drop-here { box-shadow: inset 0 2px var(--accent-bg-color); }
";

pub fn run() -> glib::ExitCode {
    let mut b = adw::Application::builder().application_id(crate::APP_ID);
    // Test runs keep to themselves, even with Muzik open.
    if std::env::var_os("MUZIK_HOME").is_some() {
        b = b.flags(gio::ApplicationFlags::NON_UNIQUE);
    }
    let app = b.build();
    app.connect_startup(|_| {
        let css = gtk::CssProvider::new();
        css.load_from_string(CSS);
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    });
    app.connect_activate(|gapp| {
        if let Some(w) = gapp.active_window() {
            w.present();
            return;
        }
        match App::new(gapp) {
            Ok(app) => app.window.present(),
            Err(e) => {
                let w = adw::ApplicationWindow::builder().application(gapp).default_width(480).build();
                let s = adw::StatusPage::builder()
                    .icon_name("dialog-error-symbolic")
                    .title("Muzik Can't Start")
                    .description(glib::markup_escape_text(&e))
                    .build();
                let tv = adw::ToolbarView::new();
                tv.add_top_bar(&adw::HeaderBar::new());
                tv.set_content(Some(&s));
                w.set_content(Some(&tv));
                w.present();
            }
        }
    });
    // GApplication would choke on our development flags.
    app.run_with_args::<&str>(&[])
}

impl App {
    fn new(gapp: &adw::Application) -> Result<Rc<App>, String> {
        let dirs = Dirs::get();
        let settings = dirs.load_settings();
        let library = Library::open(&dirs.library_db()).map_err(|e| format!("The library can't be opened: {e}"))?;
        let (tx, rx) = async_channel::unbounded();
        let engine = Engine::new(tx)?;
        // Covers whose file has gone (the cache was cleared) are looked up again.
        let mut cover_db = library.covers();
        cover_db.retain(|_, c| c.art.as_ref().is_none_or(|p| p.is_file()));
        let (cover_tx, cover_rx) = async_channel::unbounded();
        let covers = Covers::start(dirs.art(), cover_tx);

        let window = adw::ApplicationWindow::builder()
            .application(gapp)
            .title("Muzik")
            .default_width(1180)
            .default_height(760)
            .width_request(360)
            .height_request(400)
            .build();

        // The graph reads the engine's analysis frames through the app,
        // which doesn't exist yet: it gets a weak reference once it does.
        let graph_source: Rc<RefCell<Option<std::rc::Weak<App>>>> = Default::default();
        let gs = graph_source.clone();
        let graph = graph::Graph::new(Rc::new(move |f| {
            if let Some(app) = gs.borrow().as_ref().and_then(|w| w.upgrade()) {
                if let Ok(log) = app.engine.frames().lock() {
                    f(&log);
                }
            }
        }));
        if settings.graph == "levels" {
            graph.set_mode(graph::Mode::Levels);
        }
        let np = NowPlaying::new(graph);
        let pages = Pages::new();

        // Sidebar.
        let sidebar = gtk::ListBox::new();
        sidebar.add_css_class("navigation-sidebar");
        for (name, title, icon) in pages::SECTIONS {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.set_margin_start(6);
            row.append(&gtk::Image::from_icon_name(icon));
            row.append(&gtk::Label::new(Some(title)));
            let r = gtk::ListBoxRow::builder().child(&row).name(*name).build();
            sidebar.append(&r);
        }
        let spinner = adw::Spinner::new();
        spinner.set_visible(false);
        spinner.set_tooltip_text(Some("Updating the library…"));
        let side_header = adw::HeaderBar::new();
        side_header.pack_start(&spinner);
        let menu = gio::Menu::new();
        menu.append(Some("_Preferences"), Some("app.preferences"));
        menu.append(Some("_Rescan Library"), Some("app.rescan"));
        menu.append(Some("_Keyboard Shortcuts"), Some("win.show-help-overlay"));
        menu.append(Some("_About Muzik"), Some("app.about"));
        let menu_button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&menu)
            .primary(true)
            .tooltip_text("Main Menu")
            .build();
        side_header.pack_end(&menu_button);
        let side_tv = adw::ToolbarView::new();
        side_tv.add_top_bar(&side_header);
        let side_scroll = gtk::ScrolledWindow::builder().child(&sidebar).vexpand(true).build();
        side_tv.set_content(Some(&side_scroll));

        let split = adw::NavigationSplitView::new();
        split.set_sidebar(Some(&adw::NavigationPage::new(&side_tv, "Muzik")));
        split.set_content(Some(&adw::NavigationPage::new(&pages.stack, "Library")));
        split.set_min_sidebar_width(180.0);
        split.set_max_sidebar_width(240.0);

        let outer = adw::ToolbarView::new();
        outer.set_content(Some(&split));
        outer.add_bottom_bar(&np.root);
        outer.set_bottom_bar_style(adw::ToolbarStyle::Raised);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&outer));
        window.set_content(Some(&toasts));

        let bp = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 700sp").unwrap());
        bp.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(bp);

        let app = Rc::new(App {
            window,
            toasts,
            engine,
            library: RefCell::new(library),
            dirs,
            settings: RefCell::new(settings),
            queue: Default::default(),
            art: Default::default(),
            np,
            pages,
            sidebar,
            split,
            spinner,
            scanning: Cell::new(false),
            rescan_again: Cell::new(false),
            heard_index: Cell::new(None),
            shown: Default::default(),
            covers,
            cover_db: RefCell::new(cover_db),
            cover_asked: Default::default(),
            queue_wired: Cell::new(false),
            failures: Cell::new(0),
            folders_changed: Default::default(),
            mpris: Default::default(),
            tracks_by_path: Default::default(),
            adding: Default::default(),
            playlist_view: Default::default(),
        });
        graph_source.replace(Some(Rc::downgrade(&app)));

        app.wire(gapp);
        pages::wire(&app);
        playlists::wire(&app);
        app.load_library();
        pages::refresh_stations(&app);
        pages::refresh_queue(&app);
        app.rescan();
        crate::mpris::start(&app);

        let weak = Rc::downgrade(&app);
        glib::spawn_future_local(async move {
            while let Ok(found) = cover_rx.recv().await {
                let Some(a) = weak.upgrade() else { break };
                a.cover_found(found);
            }
        });
        // libVLC events, on the main loop.
        let a = app.clone();
        glib::spawn_future_local(async move {
            while let Ok(ev) = rx.recv().await {
                a.on_engine_event(ev);
            }
        });
        // The now-playing bar follows what is heard.
        let weak = Rc::downgrade(&app);
        glib::timeout_add_local(Duration::from_millis(200), move || match weak.upgrade() {
            Some(a) => {
                a.tick();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        if let Ok(s) = std::env::var("MUZIK_SCRIPT") {
            script::run(&app, &s);
        }
        Ok(app)
    }

    fn wire(self: &Rc<Self>, gapp: &adw::Application) {
        // Sidebar → page.
        let a = self.clone();
        self.sidebar.connect_row_selected(move |_, row| {
            if let Some(row) = row {
                a.show_section(&row.widget_name());
            }
        });
        if let Some(first) = self.sidebar.row_at_index(0) {
            self.sidebar.select_row(Some(&first));
        }

        // Transport.
        let a = self.clone();
        self.np.play.connect_clicked(move |_| a.toggle_play());
        let a = self.clone();
        self.np.next.connect_clicked(move |_| a.skip(1));
        let a = self.clone();
        self.np.prev.connect_clicked(move |_| a.previous());
        let a = self.clone();
        self.np.shuffle.connect_toggled(move |b| a.set_shuffle(b.is_active()));
        let a = self.clone();
        self.np.repeat.connect_clicked(move |_| a.set_repeat(a.repeat().cycle()));
        let (shuffle, repeat) = {
            let s = self.settings.borrow();
            (s.shuffle, s.repeat)
        };
        self.set_shuffle(shuffle);
        self.set_repeat(repeat);
        let a = self.clone();
        self.np.position.connect_change_value(move |_, _, v| {
            a.seek_to((v * 1e6) as i64);
            glib::Propagation::Proceed
        });
        let vol = self.settings.borrow().volume;
        self.np.volume.set_value(vol);
        self.np.set_volume_icon(vol);
        self.engine.set_volume((vol * vol * vol) as f32);
        let a = self.clone();
        self.np.volume.connect_value_changed(move |s| {
            let v = s.value();
            a.engine.set_volume((v * v * v) as f32);
            a.np.set_volume_icon(v);
            a.settings.borrow_mut().volume = v;
            a.save_settings();
        });
        let a = self.clone();
        self.np.bookmark.connect_clicked(move |_| a.toggle_bookmark());
        let a = Rc::downgrade(self);
        let add = playlists::add_button(self, move || {
            a.upgrade()
                .and_then(|a| a.current_index().and_then(|i| a.queue.borrow().get(i)))
                .map(|i| vec![playlists::entry_for(&i)])
                .unwrap_or_default()
        });
        add.add_css_class("flat");
        add.add_css_class("circular");
        add.set_valign(gtk::Align::Center);
        add.set_visible(false);
        self.np.bookmark.parent().and_downcast::<gtk::Box>().unwrap().insert_child_after(&add, Some(&self.np.bookmark));
        self.np.add.replace(Some(add));
        let a = self.clone();
        self.np.graph.connect_mode_changed(move |m| {
            a.settings.borrow_mut().graph = match m {
                graph::Mode::Spectrum => "spectrum",
                graph::Mode::Levels => "levels",
            }
            .into();
            a.save_settings();
        });

        // Actions.
        let action = |name: &str, f: Box<dyn Fn()>| {
            let act = gio::SimpleAction::new(name, None);
            act.connect_activate(move |_, _| f());
            gapp.add_action(&act);
        };
        let a = self.clone();
        action("preferences", Box::new(move || dialogs::preferences(&a)));
        let a = self.clone();
        action("add-folder", Box::new(move || dialogs::add_folder(&a)));
        let a = self.clone();
        action("rescan", Box::new(move || a.rescan()));
        let a = self.clone();
        action("about", Box::new(move || a.about()));
        let a = self.clone();
        action("play-pause", Box::new(move || a.toggle_play()));
        let a = self.clone();
        action("next", Box::new(move || a.skip(1)));
        let a = self.clone();
        action("previous", Box::new(move || a.previous()));
        let a = self.clone();
        action("shuffle", Box::new(move || a.set_shuffle(!a.np.shuffle.is_active())));
        let a = self.clone();
        action("repeat", Box::new(move || a.set_repeat(a.repeat().cycle())));
        let a = self.clone();
        action(
            "search",
            Box::new(move || {
                a.select_section("songs");
                a.pages.songs_search.grab_focus();
            }),
        );
        let a = self.clone();
        action("playlist-new", Box::new(move || playlists::new_playlist(&a, vec![], "Playlist")));
        let a = self.clone();
        action(
            "playlist-new-with",
            Box::new(move || {
                let entries = a.adding.borrow().clone();
                playlists::new_playlist(&a, entries, "Playlist");
            }),
        );
        let a = self.clone();
        action(
            "play-adding",
            Box::new(move || {
                let entries = a.adding.borrow().clone();
                let lib = a.tracks_by_path.borrow();
                let tracks: Vec<Rc<Track>> = entries
                    .iter()
                    .filter_map(|e| match e {
                        Entry::Track(p) => lib.get(p).cloned(),
                        Entry::Stream { .. } => None,
                    })
                    .collect();
                drop(lib);
                a.play_tracks(&tracks, 0);
            }),
        );
        let act = gio::SimpleAction::new("playlist-add", Some(glib::VariantTy::INT64));
        let a = self.clone();
        act.connect_activate(move |_, v| {
            if let Some(id) = v.and_then(|v| v.get::<i64>()) {
                let entries = a.adding.borrow().clone();
                playlists::add(&a, id, &entries);
            }
        });
        gapp.add_action(&act);
        let w = self.window.clone();
        action("quit", Box::new(move || w.close()));
        gapp.set_accels_for_action("app.quit", &["<Control>q"]);
        gapp.set_accels_for_action("app.preferences", &["<Control>comma"]);
        gapp.set_accels_for_action("app.search", &["<Control>f"]);
        gapp.set_accels_for_action("app.play-pause", &["<Control>space"]);
        gapp.set_accels_for_action("app.next", &["<Control>Right"]);
        gapp.set_accels_for_action("app.previous", &["<Control>Left"]);
        gapp.set_accels_for_action("app.shuffle", &["<Control>u"]);
        gapp.set_accels_for_action("app.repeat", &["<Control>r"]);
    }

    pub fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::new(text));
    }

    pub fn add_toast(&self, t: adw::Toast) {
        self.toasts.add_toast(t);
    }

    /// Sets what the next "Add to Playlist" menu choice adds.
    pub fn set_adding(&self, entries: Vec<Entry>) {
        self.adding.replace(entries);
    }

    pub fn save_settings(&self) {
        self.dirs.save_settings(&self.settings.borrow());
    }

    fn show_section(&self, name: &str) {
        self.pages.stack.set_visible_child_name(name);
        let title = pages::SECTIONS.iter().find(|s| s.0 == name).map_or("Muzik", |s| s.1);
        if let Some(c) = self.split.content() {
            c.set_title(title);
        }
        self.split.set_show_content(true);
    }

    pub fn select_section(&self, name: &str) {
        let mut i = 0;
        while let Some(row) = self.sidebar.row_at_index(i) {
            if row.widget_name() == name {
                self.sidebar.select_row(Some(&row));
                return;
            }
            i += 1;
        }
    }

    fn about(&self) {
        let d = adw::AboutDialog::builder()
            .application_name("Muzik")
            .application_icon(crate::APP_ID)
            .version(env!("CARGO_PKG_VERSION"))
            .developer_name("The Muzik developers")
            .license_type(gtk::License::Gpl30)
            .website("https://github.com/jridder/muzik")
            .issue_url("https://github.com/jridder/muzik/issues")
            .comments("A music player for your library and internet radio")
            .build();
        d.add_credit_section(Some("Playback by"), &[&format!("libVLC {}", vlc::version())]);
        d.present(Some(&self.window));
    }

    // ----- Library -----------------------------------------------------------

    fn load_library(self: &Rc<Self>) {
        let tracks = self.library.borrow().tracks();
        self.tracks_by_path.replace(tracks.iter().map(|t| (t.path.clone(), t.clone())).collect());
        let albums: Vec<Rc<library::Album>> = library::albums(&tracks).into_iter().map(Rc::new).collect();
        let artists: Vec<(String, Vec<Rc<library::Album>>)> = library::artists(
            &albums.iter().map(|a| (**a).clone()).collect::<Vec<_>>(),
        )
        .into_iter()
        .map(|(name, idx)| (name, idx.into_iter().map(|i| albums[i].clone()).collect()))
        .collect();

        for al in &albums {
            if al.art.borrow().is_some() {
                continue;
            }
            match self.cover_db.borrow().get(&al.key()).and_then(|c| c.art.clone()) {
                Some(p) => {
                    al.art.replace(Some(p));
                }
                None if !al.title.is_empty() && !al.artist.is_empty() => {
                    self.want_cover(Request::Album { artist: al.artist.clone(), album: al.title.clone() });
                }
                None => {}
            }
        }

        let p = &self.pages;
        let objs: Vec<glib::BoxedAnyObject> = tracks.iter().map(|t| glib::BoxedAnyObject::new(t.clone())).collect();
        p.songs_store.splice(0, p.songs_store.n_items(), &objs);
        let objs: Vec<glib::BoxedAnyObject> = albums.iter().map(|a| glib::BoxedAnyObject::new(a.clone())).collect();
        p.albums_store.splice(0, p.albums_store.n_items(), &objs);
        let objs: Vec<glib::BoxedAnyObject> = artists.into_iter().map(glib::BoxedAnyObject::new).collect();
        p.artists_store.splice(0, p.artists_store.n_items(), &objs);

        let empty = tracks.is_empty();
        p.songs_stack.set_visible_child_name(if empty { "empty" } else { "content" });
        for nav in [&p.albums_nav, &p.artists_nav] {
            if let Some(page) = nav.find_page(if std::ptr::eq(nav, &p.albums_nav) { "albums" } else { "artists" })
                && let Some(stack) = page
                    .child()
                    .and_downcast::<adw::ToolbarView>()
                    .and_then(|tv| tv.content())
                    .and_downcast::<gtk::Stack>()
            {
                stack.set_visible_child_name(if empty { "empty" } else { "content" });
            }
        }
        let scanning = self.scanning.get();
        for s in &p.empty_pages {
            s.set_description(Some(if scanning {
                "Looking for music in your folders…"
            } else if self.settings.borrow().folders.is_empty() {
                "Add a folder with music, and Muzik will find the songs in it."
            } else {
                "No music was found in your music folders. Add another folder?"
            }));
        }
        // Song counts and missing songs follow the library.
        playlists::refresh(self);
    }

    /// Scans the music folders in the background, then reloads the views.
    pub fn rescan(self: &Rc<Self>) {
        if self.scanning.replace(true) {
            self.rescan_again.set(true);
            return;
        }
        self.spinner.set_visible(true);
        let folders = self.settings.borrow().folders.clone();
        let known = self.library.borrow().file_stamps();
        let art_dir = self.dirs.art();
        let (tx, rx) = async_channel::bounded::<library::scan::Changes>(1);
        let (ptx, prx) = async_channel::unbounded::<library::scan::Progress>();
        std::thread::spawn(move || {
            let changes = library::scan::scan(&folders, &known, &art_dir, |p| {
                let _ = ptx.send_blocking(p);
            });
            let _ = tx.send_blocking(changes);
        });
        let spinner = self.spinner.clone();
        glib::spawn_future_local(async move {
            use library::scan::Progress;
            while let Ok(p) = prx.recv().await {
                spinner.set_tooltip_text(Some(&match p {
                    Progress::Walking { seen, to_read } => {
                        format!("Looking for music… {seen} files, {to_read} new or changed")
                    }
                    Progress::Reading { done, total } => format!("Reading tags… {done} of {total}"),
                }));
            }
        });
        let a = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(changes) = rx.recv().await {
                let n = changes.updated.len() + changes.removed.len();
                if n > 0 {
                    if let Err(e) = a.library.borrow_mut().apply(&changes) {
                        a.toast(&format!("Couldn't update the library: {e}"));
                    }
                    a.art.clear();
                }
                a.scanning.set(false);
                a.spinner.set_visible(false);
                if n > 0 || a.pages.songs_store.n_items() == 0 {
                    a.load_library();
                }
                log::info!("library scan: {} new or changed, {} removed", changes.updated.len(), changes.removed.len());
                if a.rescan_again.replace(false) {
                    a.rescan();
                }
            }
        });
    }

    // ----- Covers ------------------------------------------------------------

    /// Starts an online lookup, unless it was done (or is off).
    fn want_cover(&self, r: Request) {
        if !self.settings.borrow().online_covers {
            return;
        }
        let key = r.key();
        if let Some(c) = self.cover_db.borrow().get(&key)
            && (c.art.is_some() || unix_now() - c.checked < COVER_RETRY)
        {
            return;
        }
        if self.cover_asked.borrow_mut().insert(key) {
            self.covers.request(r);
        }
    }

    /// Asks again for what is missing (after turning lookups on).
    pub fn look_for_covers(self: &Rc<Self>) {
        self.cover_asked.borrow_mut().clear();
        for i in 0..self.pages.albums_store.n_items() {
            let Some(o) = self.pages.albums_store.item(i).and_downcast::<glib::BoxedAnyObject>() else { continue };
            let al = o.borrow::<Rc<library::Album>>().clone();
            if al.art.borrow().is_none() && !al.title.is_empty() && !al.artist.is_empty() {
                self.want_cover(Request::Album { artist: al.artist.clone(), album: al.title.clone() });
            }
        }
    }

    fn cover_found(&self, f: covers::Found) {
        let key = f.request.key();
        if f.offline {
            // Try again another time.
            self.cover_asked.borrow_mut().remove(&key);
            return;
        }
        let cover = Cover { art: f.art.clone(), album: f.album, checked: unix_now() };
        if let Err(e) = self.library.borrow().set_cover(&key, &cover) {
            log::warn!("couldn't remember a cover: {e}");
        }
        self.cover_db.borrow_mut().insert(key.clone(), cover);
        let (Some(art), Request::Album { .. }) = (f.art, &f.request) else { return };
        // Show it on the album's tile (the artist pages share the album).
        let store = &self.pages.albums_store;
        for i in 0..store.n_items() {
            let Some(o) = store.item(i).and_downcast::<glib::BoxedAnyObject>() else { continue };
            let al = o.borrow::<Rc<library::Album>>().clone();
            if al.art.borrow().is_none() && al.key() == key {
                al.art.replace(Some(art.clone()));
                // A new object, or the grid keeps the tile as it is.
                store.splice(i, 1, &[glib::BoxedAnyObject::new(al)]);
            }
        }
    }

    /// Artist and title of the song a station says it is playing.
    fn stream_song(item: &Item) -> Option<(String, String)> {
        let title = item.info.lock().unwrap().title.clone()?;
        covers::split_stream_title(&title)
    }

    /// What to show for `item`, with covers found online.
    fn describe(&self, item: Option<&Rc<Item>>) -> Shown {
        let Some(item) = item else {
            return Shown { title: "Not Playing".into(), ..Default::default() };
        };
        let mut s = Shown { title: item.title(), subtitle: item.subtitle(), ..Default::default() };
        let db = self.cover_db.borrow();
        match &item.source {
            crate::queue::Source::Track(t) => {
                s.artist = t.artist.clone();
                s.album = t.album.clone();
                s.art = t.art.clone().or_else(|| {
                    db.get(&library::album_key(t.album_key_artist(), &t.album)).and_then(|c| c.art.clone())
                });
            }
            crate::queue::Source::Stream { .. } => {
                s.artist = s.subtitle.clone();
                if let Some((artist, song)) = Self::stream_song(item) {
                    let key = covers::song_key(&artist, &song);
                    match db.get(&key) {
                        Some(c) => {
                            s.art = c.art.clone();
                            if let Some(al) = &c.album {
                                s.subtitle = format!("{} · {al}", s.subtitle);
                                s.album = al.clone();
                            }
                        }
                        None => {
                            drop(db);
                            self.want_cover(Request::Song { artist: artist.clone(), title: song.clone() });
                        }
                    }
                    // For MPRIS: the song, by its artist, on the station.
                    s.artist = artist;
                    s.title = song;
                }
            }
        }
        s
    }

    // ----- Playback ----------------------------------------------------------

    pub fn play_tracks(self: &Rc<Self>, tracks: &[Rc<Track>], start: usize) {
        self.play_items(tracks.iter().cloned().map(Item::track).collect(), start);
    }

    /// Replaces the queue with `items` and plays `items[start]`.
    pub fn play_items(self: &Rc<Self>, items: Vec<Rc<Item>>, start: usize) {
        if start >= items.len() {
            return;
        }
        let start = self.queue.borrow_mut().replace(items, start);
        self.start(start);
        pages::refresh_queue(self);
    }

    /// Shuffle buttons: turns shuffling on and plays `items` from a random one.
    pub fn play_shuffled(self: &Rc<Self>, mut items: Vec<Rc<Item>>) {
        if items.is_empty() {
            return;
        }
        self.queue.borrow_mut().set_shuffled(false, None);
        self.set_shuffle(true);
        crate::queue::shuffle(&mut items);
        self.play_items(items, 0);
    }

    /// Plays queue item `i`.
    pub fn play_index(&self, i: usize) {
        if i < self.queue.borrow().items.len() {
            self.queue.borrow_mut().start_at(i);
            self.start(i);
        }
    }

    fn start(&self, i: usize) {
        let (first, len) = {
            let q = self.queue.borrow();
            let Some(first) = q.get(i) else { return };
            (first, q.items.len())
        };
        log::info!("play {} (item {} of {len})", first.title(), i + 1);
        // Mark the starting item before libVLC reports it.
        self.heard_index.set(None);
        let Some(media) = first.media() else {
            self.toast("Couldn't open that");
            return;
        };
        self.engine.play(&media);
        self.show_item(Some(&first));
        self.np.set_playing(true);
        self.np.clear_position();
    }

    /// Turns shuffling on or off, keeping what is playing.
    pub fn set_shuffle(self: &Rc<Self>, on: bool) {
        if self.np.shuffle.is_active() != on {
            // Comes back here through the button's toggled handler.
            self.np.shuffle.set_active(on);
            return;
        }
        let current = self.current_index();
        let moved = self.queue.borrow_mut().set_shuffled(on, current);
        log::debug!(
            "shuffle {on}: now item {moved:?} of [{}]",
            self.queue.borrow().items.iter().map(|i| i.title()).collect::<Vec<_>>().join(", ")
        );
        if moved != current {
            self.heard_index.set(moved);
        }
        self.requeue_next();
        pages::refresh_queue(self);
        if self.settings.borrow().shuffle != on {
            self.settings.borrow_mut().shuffle = on;
            self.save_settings();
        }
    }

    pub fn set_repeat(&self, r: Repeat) {
        self.queue.borrow_mut().repeat = r;
        self.np.set_repeat(r);
        self.requeue_next();
        if self.settings.borrow().repeat != r {
            self.settings.borrow_mut().repeat = r;
            self.save_settings();
        }
    }

    pub fn repeat(&self) -> Repeat {
        self.queue.borrow().repeat
    }

    /// After the order changed: tell libVLC what follows the item it is
    /// decoding.
    fn requeue_next(&self) {
        let (decoding, next) = {
            let q = self.queue.borrow();
            (q.decoding.is_some(), q.next_to_decode())
        };
        if decoding {
            self.engine.set_next(next.as_ref().and_then(|n| n.media()).as_ref());
        }
    }

    fn current_index(&self) -> Option<usize> {
        let q = self.queue.borrow();
        self.heard_index.get().or(q.decoding).or(q.pending)
    }

    pub fn is_playing(&self) -> bool {
        matches!(self.engine.state(), State::Playing | State::Opening)
    }

    pub fn stop(&self) {
        self.engine.stop();
        self.np.set_playing(false);
    }

    /// Where in the item being heard the listener is.
    pub fn position_us(&self) -> Option<i64> {
        self.engine.heard().and_then(|h| h.time_us)
    }

    pub fn toggle_play(self: &Rc<Self>) {
        match self.engine.state() {
            State::Playing | State::Opening => self.engine.set_paused(true),
            State::Paused => self.engine.set_paused(false),
            _ if self.queue.borrow().items.is_empty() => self.play_all_songs(),
            _ => {
                let i = self.current_index().unwrap_or(0);
                self.play_index(i);
            }
        }
    }

    /// Play with nothing queued: every song, as the Songs table lists them
    /// (shuffled when shuffle is on).
    fn play_all_songs(self: &Rc<Self>) {
        let Some(model) = self.pages.songs_view.model() else { return };
        let tracks: Vec<Rc<Track>> = (0..model.n_items())
            .filter_map(|i| model.item(i).and_downcast::<glib::BoxedAnyObject>())
            .map(|o| o.borrow::<Rc<Track>>().clone())
            .collect();
        if tracks.is_empty() {
            self.toast("No songs yet: add a music folder in Preferences");
            return;
        }
        let start = if self.queue.borrow().shuffled() {
            let mut i: Vec<usize> = (0..tracks.len()).collect();
            crate::queue::shuffle(&mut i);
            i[0]
        } else {
            0
        };
        self.play_tracks(&tracks, start);
    }

    pub fn skip(&self, by: isize) {
        let to = self.current_index().and_then(|i| self.queue.borrow().step(i, by));
        if let Some(j) = to {
            self.play_index(j);
        }
    }

    /// Whether Next (1) or Previous (-1) has somewhere to go.
    pub fn can_skip(&self, by: isize) -> bool {
        self.current_index().is_some_and(|i| self.queue.borrow().step(i, by).is_some())
    }

    /// Back to the start of the song, or to the previous one near its start.
    pub fn previous(&self) {
        let t = self.engine.heard().and_then(|h| h.time_us).unwrap_or(0);
        if t > 3_000_000 && self.engine.is_seekable() {
            self.seek_to(0);
        } else {
            self.skip(-1);
        }
    }

    pub fn seek_to(&self, us: i64) {
        // Seek in what is heard; if libVLC is already decoding the next
        // track (the end of the previous one is still playing), restart it.
        let heard = self.heard_index.get();
        let decoding = self.queue.borrow().decoding;
        if heard.is_some() && heard != decoding {
            self.play_index(heard.unwrap());
        }
        self.engine.seek_us(us);
        if let Some(m) = self.mpris.borrow().as_ref() {
            m.seeked(us);
        }
        self.np.seek_hold_until.set(crate::engine::output::monotonic_us() + 600_000);
        self.np.elapsed.set_text(&nowplaying::format_time(us));
    }

    fn on_engine_event(self: &Rc<Self>, ev: EngineEvent) {
        match ev {
            EngineEvent::Decoding { generation, media } => {
                let next = self.queue.borrow_mut().decoding(generation, &media);
                log::debug!(
                    "decoding #{generation} {} → queue item {:?}",
                    media.mrl(),
                    self.queue.borrow().decoding
                );
                self.engine.set_next(next.as_ref().and_then(|n| n.media()).as_ref());
            }
            EngineEvent::State(s) => {
                self.np.set_playing(matches!(s, State::Playing | State::Opening));
            }
            EngineEvent::Meta(_) => {
                // Stream titles change while playing; the tick picks them up.
            }
            EngineEvent::Ended(media, StopReason::Error) => {
                let found = {
                    let q = self.queue.borrow();
                    q.find_media(&media).map(|i| (i, q.items[i].clone()))
                };
                match found {
                    // Muzik's own stream reader failed: try libVLC's.
                    Some((i, item)) if item.fall_back_to_libvlc() => {
                        log::info!("retrying {} with libVLC's own http access", item.title());
                        self.play_index(i);
                    }
                    Some((i, item)) => {
                        self.toast(&format!("Couldn't play “{}”", item.title()));
                        // A song that won't play: go on to the next, unless
                        // libVLC already has, or nothing in the queue plays.
                        let next = {
                            let q = self.queue.borrow();
                            let stuck = q.decoding.is_none_or(|d| d == i);
                            let tries = self.failures.get() < q.items.len();
                            q.following(i).filter(|&n| n != i && stuck && tries && !item.is_stream())
                        };
                        if let Some(n) = next {
                            self.failures.set(self.failures.get() + 1);
                            self.play_index(n);
                        }
                    }
                    None => self.toast(&format!("Couldn't play “{}”", media.mrl())),
                }
            }
            EngineEvent::Ended(..) => {}
        }
    }

    fn tick(self: &Rc<Self>) {
        let heard = self.engine.heard();
        let index = heard.as_ref().and_then(|h| self.queue.borrow().index_of_generation(h.generation));
        if index.is_some() && index != self.heard_index.get() {
            self.heard_index.set(index);
            self.failures.set(0);
            pages::refresh_queue(self);
        }
        let item = self.current_index().and_then(|i| self.queue.borrow().get(i));
        if self.show_item(item.as_ref()) && item.as_ref().is_some_and(|i| i.is_stream()) {
            // A stream's now-playing title shows in the queue too.
            pages::refresh_queue(self);
        }
        let mut position = None;
        let mut length = None;
        if let (Some(h), Some(item)) = (&heard, &item)
            && index.is_some()
        {
            length = item.duration_us().or_else(|| if item.is_stream() { None } else { self.engine.length_us() });
            position = h.time_us;
            self.np.set_position(h.time_us.unwrap_or(0), length);
        }
        if let Some(m) = self.mpris.borrow().as_ref() {
            let shown = item.is_some().then(|| self.shown.borrow().clone());
            m.update(crate::mpris::State {
                playing: self.is_playing(),
                item: shown.as_ref(),
                index: self.current_index(),
                can_next: self.can_skip(1),
                position_us: position,
                length_us: length,
                shuffle: self.queue.borrow().shuffled(),
                repeat: self.repeat(),
            });
        }
    }

    /// Shows `item` in the now-playing bar; returns whether anything changed.
    fn show_item(&self, item: Option<&Rc<Item>>) -> bool {
        let new = self.describe(item);
        if *self.shown.borrow() == new {
            return false;
        }
        // The bar shows a stream by name, with the song under it.
        let title = match item {
            Some(i) if i.is_stream() => i.title(),
            _ => new.title.clone(),
        };
        self.np.title.set_text(&title);
        self.np.subtitle.set_text(&new.subtitle);
        self.np.title.set_tooltip_text(Some(&title));
        self.np.subtitle.set_tooltip_text(Some(&new.subtitle));
        if self.shown.borrow().art != new.art || item.is_none() {
            art::set_image(&self.np.art, &self.art, new.art.as_deref(), 48);
            self.np.art.set_overflow(gtk::Overflow::Hidden);
        }
        let is_stream = item.is_some_and(|i| i.is_stream());
        self.np.bookmark.set_visible(is_stream);
        if let Some(add) = self.np.add.borrow().as_ref() {
            add.set_visible(item.is_some());
        }
        if is_stream {
            self.np.position.set_sensitive(false);
        }
        self.shown.replace(new);
        self.update_bookmark_button();
        true
    }

    fn current_stream_url(&self) -> Option<String> {
        let i = self.current_index()?;
        self.queue.borrow().get(i)?.url().map(str::to_string)
    }

    pub fn update_bookmark_button(&self) {
        let Some(url) = self.current_stream_url() else { return };
        let saved = self.library.borrow().station_by_url(&url).is_some();
        self.np.bookmark.set_icon_name(if saved { "starred-symbolic" } else { "non-starred-symbolic" });
        self.np.bookmark.set_tooltip_text(Some(if saved {
            "Remove Bookmark"
        } else {
            "Bookmark this stream"
        }));
    }

    pub fn toggle_bookmark(self: &Rc<Self>) {
        let Some(url) = self.current_stream_url() else { return };
        let existing = self.library.borrow().station_by_url(&url);
        let result = match existing {
            Some(s) => self.library.borrow().remove_station(s.id).map(|_| "Bookmark removed".to_string()),
            None => {
                let name = self
                    .current_index()
                    .and_then(|i| self.queue.borrow().get(i))
                    .map(|i| i.title())
                    .unwrap_or_else(|| url.clone());
                self.library.borrow().add_station(&name, &url).map(|s| format!("Bookmarked “{}”", s.name))
            }
        };
        match result {
            Ok(msg) => self.toast(&msg),
            Err(e) => self.toast(&format!("Couldn't change the bookmark: {e}")),
        }
        pages::refresh_stations(self);
        self.update_bookmark_button();
    }
}
