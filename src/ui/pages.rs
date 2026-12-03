//! The browsing pages: Songs, Albums, Artists, Streams and Queue.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib, pango};

use super::App;
use super::art;
use super::nowplaying::format_time;
use crate::library::{Album, Station, Track};
use crate::queue::Item;

pub const SECTIONS: &[(&str, &str, &str)] = &[
    ("songs", "Songs", "audio-x-generic-symbolic"),
    ("albums", "Albums", "media-optical-cd-audio-symbolic"),
    ("artists", "Artists", "system-users-symbolic"),
    ("playlists", "Playlists", "view-list-bullet-symbolic"),
    ("streams", "Streams", "network-wireless-symbolic"),
    ("queue", "Queue", "view-list-symbolic"),
];

pub struct Pages {
    pub stack: gtk::Stack,
    pub songs_store: gio::ListStore,
    pub songs_filter: gtk::CustomFilter,
    pub songs_model: gtk::SortListModel,
    pub songs_view: gtk::ColumnView,
    pub songs_search: gtk::SearchEntry,
    pub songs_stack: gtk::Stack,
    pub albums_store: gio::ListStore,
    pub albums_nav: adw::NavigationView,
    pub albums_grid: gtk::GridView,
    pub artists_store: gio::ListStore,
    pub artists_nav: adw::NavigationView,
    pub artists_list: gtk::ListView,
    pub stations: adw::PreferencesGroup,
    pub station_rows: std::cell::RefCell<Vec<adw::ActionRow>>,
    pub stream_url: adw::EntryRow,
    pub add_station: gtk::Button,
    pub playlists: super::playlists::Section,
    pub queue_list: gtk::ListBox,
    pub queue_save: gtk::Button,
    /// Right-click on a song in the Songs table: (cell widget, x, y, row).
    pub songs_context: SongsContext,
    pub queue_stack: gtk::Stack,
    pub empty_pages: Vec<adw::StatusPage>,
}

/// A page with its own header bar, for the content side of the split view.
pub fn page(title: &str, tag: &str, content: &impl IsA<gtk::Widget>, header: Option<&adw::HeaderBar>) -> adw::NavigationPage {
    let tv = adw::ToolbarView::new();
    let hb = header.cloned().unwrap_or_default();
    tv.add_top_bar(&hb);
    tv.set_content(Some(content));
    adw::NavigationPage::builder().title(title).tag(tag).child(&tv).build()
}

fn empty_library() -> adw::StatusPage {
    let b = gtk::Button::with_label("Add Music Folder…");
    b.set_action_name(Some("app.add-folder"));
    b.add_css_class("pill");
    b.add_css_class("suggested-action");
    b.set_halign(gtk::Align::Center);
    adw::StatusPage::builder()
        .icon_name("folder-music-symbolic")
        .title("No Music Yet")
        .description("Add a folder with music, and Muzik will find the songs in it.")
        .child(&b)
        .build()
}

fn with_empty(content: &impl IsA<gtk::Widget>, empty: &adw::StatusPage) -> gtk::Stack {
    let s = gtk::Stack::new();
    s.add_named(content, Some("content"));
    s.add_named(empty, Some("empty"));
    s
}

pub type SongsContext = Rc<std::cell::RefCell<Option<Box<dyn Fn(&gtk::Widget, f64, f64, u32)>>>>;

fn label_factory(
    text: impl Fn(&Track) -> String + 'static,
    dim: bool,
    numeric: bool,
    context: &SongsContext,
) -> gtk::SignalListItemFactory {
    let f = gtk::SignalListItemFactory::new();
    let context = context.clone();
    f.connect_setup(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let l = gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).build();
        let weak = item.downgrade();
        let ctx = context.clone();
        super::playlists::on_context_click(&l, move |x, y| {
            if let (Some(item), Some(f)) = (weak.upgrade(), ctx.borrow().as_ref())
                && let Some(w) = item.child()
            {
                f(&w, x, y, item.position());
            }
        });
        if dim {
            l.add_css_class("dim-label");
        }
        if numeric {
            l.add_css_class("numeric");
            l.set_xalign(1.0);
        }
        item.set_child(Some(&l));
    });
    f.connect_bind(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let obj = item.item().and_downcast::<glib::BoxedAnyObject>().unwrap();
        let t = obj.borrow::<Rc<Track>>();
        item.child().and_downcast::<gtk::Label>().unwrap().set_text(&text(&t));
    });
    f
}

fn track_sorter(key: impl Fn(&Track) -> String + 'static) -> gtk::CustomSorter {
    gtk::CustomSorter::new(move |a, b| {
        let a = a.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let b = b.downcast_ref::<glib::BoxedAnyObject>().unwrap();
        let (a, b) = (a.borrow::<Rc<Track>>(), b.borrow::<Rc<Track>>());
        key(&a).cmp(&key(&b)).into()
    })
}

impl Pages {
    pub fn new() -> Pages {
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        let mut empty_pages = vec![];

        // Songs: a sortable, searchable table.
        let songs_store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let songs_filter = gtk::CustomFilter::new(|_| true);
        let filtered = gtk::FilterListModel::new(Some(songs_store.clone()), Some(songs_filter.clone()));
        let songs_model = gtk::SortListModel::new(Some(filtered), None::<gtk::Sorter>);
        // Several songs can be selected (Ctrl/Shift-click) to add them to a
        // playlist together.
        let sel = gtk::MultiSelection::new(Some(songs_model.clone()));
        let songs_context: SongsContext = Default::default();
        let songs_view = gtk::ColumnView::new(Some(sel));
        songs_view.add_css_class("data-table");
        songs_view.set_reorderable(false);
        let cols: [(&str, Box<dyn Fn(&Track) -> String>, Box<dyn Fn(&Track) -> String>, bool, bool); 4] = [
            ("Title", Box::new(|t| t.title.clone()), Box::new(|t| t.title.to_lowercase()), false, false),
            ("Artist", Box::new(|t| t.artist.clone()), Box::new(|t| t.artist.to_lowercase()), true, false),
            ("Album", Box::new(|t| t.album.clone()), Box::new(|t| {
                format!("{}\u{1}{:03}{:04}", t.album.to_lowercase(), t.disc_no.unwrap_or(0), t.track_no.unwrap_or(0))
            }), true, false),
            ("Time", Box::new(|t| format_time(t.duration_ms as i64 * 1000)), Box::new(|t| format!("{:012}", t.duration_ms)), true, true),
        ];
        for (name, text, key, dim, numeric) in cols {
            let col = gtk::ColumnViewColumn::new(Some(name), Some(label_factory(text, dim, numeric, &songs_context)));
            col.set_sorter(Some(&track_sorter(key)));
            col.set_resizable(true);
            col.set_expand(!numeric);
            songs_view.append_column(&col);
        }
        songs_model.set_sorter(songs_view.sorter().as_ref());
        let scroller = gtk::ScrolledWindow::builder().child(&songs_view).vexpand(true).build();
        let songs_search = gtk::SearchEntry::builder().placeholder_text("Search songs, artists, albums").build();
        let songs_header = adw::HeaderBar::new();
        let clamp = adw::Clamp::builder().maximum_size(420).child(&songs_search).build();
        songs_header.set_title_widget(Some(&clamp));
        let empty = empty_library();
        let songs_stack = with_empty(&scroller, &empty);
        empty_pages.push(empty);
        let songs_nav = adw::NavigationView::new();
        songs_nav.add(&page("Songs", "songs", &songs_stack, Some(&songs_header)));
        stack.add_named(&songs_nav, Some("songs"));

        // Albums: a grid of covers; an album opens its own page.
        let albums_store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let albums_grid = gtk::GridView::new(
            Some(gtk::NoSelection::new(Some(albums_store.clone()))),
            None::<gtk::ListItemFactory>,
        );
        albums_grid.set_single_click_activate(true);
        albums_grid.set_max_columns(16);
        albums_grid.set_min_columns(2);
        albums_grid.add_css_class("album-grid");
        let scroller = gtk::ScrolledWindow::builder().child(&albums_grid).vexpand(true).build();
        let empty = empty_library();
        let albums_stack = with_empty(&scroller, &empty);
        empty_pages.push(empty);
        let albums_nav = adw::NavigationView::new();
        albums_nav.add(&page("Albums", "albums", &albums_stack, None));
        stack.add_named(&albums_nav, Some("albums"));

        // Artists: a list; an artist opens a page of their albums.
        let artists_store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let artists_list = gtk::ListView::new(
            Some(gtk::NoSelection::new(Some(artists_store.clone()))),
            None::<gtk::ListItemFactory>,
        );
        artists_list.set_single_click_activate(true);
        artists_list.add_css_class("navigation-sidebar");
        let scroller = gtk::ScrolledWindow::builder().child(&artists_list).vexpand(true).build();
        let clamp = adw::Clamp::builder().maximum_size(720).child(&scroller).build();
        let empty = empty_library();
        let artists_stack = with_empty(&clamp, &empty);
        empty_pages.push(empty);
        let artists_nav = adw::NavigationView::new();
        artists_nav.add(&page("Artists", "artists", &artists_stack, None));
        stack.add_named(&artists_nav, Some("artists"));

        let playlists = super::playlists::section();
        stack.add_named(&playlists.nav, Some("playlists"));

        // Streams: play a URL, or a bookmark.
        let prefs = adw::PreferencesPage::new();
        let play_group = adw::PreferencesGroup::builder()
            .title("Play a Stream")
            .description("Internet radio and other streams: http(s), playlists (.m3u, .pls), and more")
            .build();
        let stream_url = adw::EntryRow::builder()
            .title("Stream URL")
            .show_apply_button(true)
            .input_purpose(gtk::InputPurpose::Url)
            .build();
        play_group.add(&stream_url);
        prefs.add(&play_group);
        let add_station = gtk::Button::from_icon_name("list-add-symbolic");
        add_station.add_css_class("flat");
        add_station.set_tooltip_text(Some("Add Bookmark"));
        let stations = adw::PreferencesGroup::builder().title("Bookmarks").header_suffix(&add_station).build();
        prefs.add(&stations);
        let streams_nav = adw::NavigationView::new();
        streams_nav.add(&page("Streams", "streams", &prefs, None));
        stack.add_named(&streams_nav, Some("streams"));

        // Queue.
        let queue_list = gtk::ListBox::new();
        queue_list.add_css_class("boxed-list");
        queue_list.set_selection_mode(gtk::SelectionMode::None);
        let clamp = adw::Clamp::builder().maximum_size(720).child(&queue_list).build();
        clamp.set_margin_top(18);
        clamp.set_margin_bottom(18);
        clamp.set_margin_start(12);
        clamp.set_margin_end(12);
        let scroller = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();
        let queue_empty = adw::StatusPage::builder()
            .icon_name("view-list-symbolic")
            .title("Nothing Queued")
            .description("Play a song, an album or a stream and it shows up here.")
            .build();
        let queue_stack = gtk::Stack::new();
        queue_stack.add_named(&scroller, Some("content"));
        queue_stack.add_named(&queue_empty, Some("empty"));
        let queue_save = gtk::Button::from_icon_name("document-save-symbolic");
        queue_save.set_tooltip_text(Some("Save as Playlist"));
        let queue_header = adw::HeaderBar::new();
        queue_header.pack_end(&queue_save);
        let queue_nav = adw::NavigationView::new();
        queue_nav.add(&page("Queue", "queue", &queue_stack, Some(&queue_header)));
        stack.add_named(&queue_nav, Some("queue"));

        Pages {
            stack,
            songs_store,
            songs_filter,
            songs_model,
            songs_view,
            songs_search,
            songs_stack,
            albums_store,
            albums_nav,
            albums_grid,
            artists_store,
            artists_nav,
            artists_list,
            stations,
            station_rows: Default::default(),
            stream_url,
            add_station,
            playlists,
            queue_list,
            queue_save,
            songs_context,
            queue_stack,
            empty_pages,
        }
    }
}

/// Connects the pages to the app (needs the app's art cache and player).
pub fn wire(app: &Rc<App>) {
    let p = &app.pages;

    // Songs.
    let search = p.songs_search.clone();
    p.songs_filter.set_filter_func(move |obj| {
        let q = search.text().to_lowercase();
        if q.is_empty() {
            return true;
        }
        let t = obj.downcast_ref::<glib::BoxedAnyObject>().unwrap().borrow::<Rc<Track>>().clone();
        q.split_whitespace().all(|w| {
            t.title.to_lowercase().contains(w)
                || t.artist.to_lowercase().contains(w)
                || t.album.to_lowercase().contains(w)
                || t.album_artist.to_lowercase().contains(w)
        })
    });
    let filter = p.songs_filter.clone();
    p.songs_search.connect_search_changed(move |_| filter.changed(gtk::FilterChange::Different));
    let a = app.clone();
    p.songs_view.connect_activate(move |_, pos| {
        let model = &a.pages.songs_model;
        let tracks: Vec<Rc<Track>> = (0..model.n_items())
            .filter_map(|i| model.item(i).and_downcast::<glib::BoxedAnyObject>())
            .map(|o| o.borrow::<Rc<Track>>().clone())
            .collect();
        a.play_tracks(&tracks, pos as usize);
    });
    let a = Rc::downgrade(app);
    p.songs_context.replace(Some(Box::new(move |w, x, y, pos| {
        let Some(a) = a.upgrade() else { return };
        let Some(sel) = a.pages.songs_view.model().and_downcast::<gtk::MultiSelection>() else { return };
        // Right-clicking outside the selection selects just that song.
        if !sel.is_selected(pos) {
            sel.select_item(pos, true);
        }
        let set = sel.selection();
        let model = &a.pages.songs_model;
        let tracks: Vec<Rc<Track>> = (0..set.size())
            .filter_map(|i| model.item(set.nth(i as u32)).and_downcast::<glib::BoxedAnyObject>())
            .map(|o| o.borrow::<Rc<Track>>().clone())
            .collect();
        let label = if tracks.len() == 1 { "_Play".to_string() } else { format!("_Play {} Songs", tracks.len()) };
        a.set_adding(super::playlists::track_entries(&tracks));
        super::playlists::popup_at(w, &super::playlists::context_menu(&a, Some(&label)), x, y);
    })));
    let a = app.clone();
    p.queue_save.connect_clicked(move |_| {
        let entries: Vec<_> = a.queue.borrow().items.iter().map(|i| super::playlists::entry_for(i)).collect();
        if !entries.is_empty() {
            super::playlists::new_playlist(&a, entries, "Queue");
        }
    });

    // Albums.
    let f = gtk::SignalListItemFactory::new();
    f.connect_setup(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let b = gtk::Box::new(gtk::Orientation::Vertical, 4);
        b.add_css_class("album-tile");
        let img = gtk::Image::new();
        img.set_overflow(gtk::Overflow::Hidden);
        let title = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .max_width_chars(18)
            .build();
        let artist = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption"])
            .max_width_chars(18)
            .build();
        b.append(&img);
        b.append(&title);
        b.append(&artist);
        item.set_child(Some(&b));
    });
    let a = app.clone();
    f.connect_bind(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let album = item.item().and_downcast::<glib::BoxedAnyObject>().unwrap().borrow::<Rc<Album>>().clone();
        let b = item.child().and_downcast::<gtk::Box>().unwrap();
        let img = b.first_child().and_downcast::<gtk::Image>().unwrap();
        let title = img.next_sibling().and_downcast::<gtk::Label>().unwrap();
        let artist = title.next_sibling().and_downcast::<gtk::Label>().unwrap();
        art::set_image(&img, &a.art, album.art().as_deref(), 160);
        title.set_text(if album.title.is_empty() { "Unknown Album" } else { &album.title });
        artist.set_text(if album.artist.is_empty() { "Unknown Artist" } else { &album.artist });
    });
    p.albums_grid.set_factory(Some(&f));
    let a = app.clone();
    p.albums_grid.connect_activate(move |_, pos| {
        if let Some(o) = a.pages.albums_store.item(pos).and_downcast::<glib::BoxedAnyObject>() {
            let album = o.borrow::<Rc<Album>>().clone();
            a.pages.albums_nav.push(&album_page(&a, &album));
        }
    });

    // Artists.
    let f = gtk::SignalListItemFactory::new();
    f.connect_setup(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
        b.set_margin_top(6);
        b.set_margin_bottom(6);
        let name = gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).build();
        let count = gtk::Label::builder().xalign(0.0).css_classes(["dim-label", "caption"]).build();
        b.append(&name);
        b.append(&count);
        item.set_child(Some(&b));
    });
    f.connect_bind(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let o = item.item().and_downcast::<glib::BoxedAnyObject>().unwrap();
        let (name, albums) = o.borrow::<(String, Vec<Rc<Album>>)>().clone();
        let b = item.child().and_downcast::<gtk::Box>().unwrap();
        let n = b.first_child().and_downcast::<gtk::Label>().unwrap();
        let c = n.next_sibling().and_downcast::<gtk::Label>().unwrap();
        n.set_text(if name.is_empty() { "Unknown Artist" } else { &name });
        let tracks: usize = albums.iter().map(|a| a.tracks.len()).sum();
        c.set_text(&format!(
            "{} album{}, {} song{}",
            albums.len(),
            if albums.len() == 1 { "" } else { "s" },
            tracks,
            if tracks == 1 { "" } else { "s" }
        ));
    });
    p.artists_list.set_factory(Some(&f));
    let a = app.clone();
    p.artists_list.connect_activate(move |_, pos| {
        if let Some(o) = a.pages.artists_store.item(pos).and_downcast::<glib::BoxedAnyObject>() {
            let (name, albums) = o.borrow::<(String, Vec<Rc<Album>>)>().clone();
            a.pages.artists_nav.push(&artist_page(&a, &name, &albums));
        }
    });

    // Streams.
    let a = app.clone();
    p.stream_url.connect_apply(move |row| {
        let url = row.text().trim().to_string();
        log::debug!("stream URL entered: {url}");
        if url.is_empty() {
            return;
        }
        if !url.contains("://") {
            a.toast("That doesn't look like a stream URL (it needs http://, https://, …)");
            return;
        }
        let name = a.library.borrow().station_by_url(&url).map_or(url.clone(), |s| s.name);
        a.play_items(vec![Item::stream(&name, &url)], 0);
    });
    let a = app.clone();
    p.add_station.connect_clicked(move |_| super::dialogs::edit_station(&a, None));
}

fn duration_text(tracks: &[Rc<Track>]) -> String {
    let ms: u64 = tracks.iter().map(|t| t.duration_ms).sum();
    let min = ms / 60_000;
    if min >= 60 { format!("{} h {} min", min / 60, min % 60) } else { format!("{min} min") }
}

pub fn album_page(app: &Rc<App>, album: &Rc<Album>) -> adw::NavigationPage {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(24);
    content.set_margin_bottom(24);
    content.set_margin_start(12);
    content.set_margin_end(12);

    let head = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    let img = art::image(&app.art, album.art().as_deref(), 180);
    img.set_overflow(gtk::Overflow::Hidden);
    head.append(&img);
    let info = gtk::Box::new(gtk::Orientation::Vertical, 6);
    info.set_valign(gtk::Align::Center);
    let title = if album.title.is_empty() { "Unknown Album" } else { &album.title };
    info.append(
        &gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .wrap(true)
            .css_classes(["title-1"])
            .build(),
    );
    info.append(
        &gtk::Label::builder()
            .label(if album.artist.is_empty() { "Unknown Artist" } else { &album.artist })
            .xalign(0.0)
            .css_classes(["title-4"])
            .build(),
    );
    let mut facts = vec![];
    if let Some(y) = album.year {
        facts.push(y.to_string());
    }
    facts.push(format!("{} song{}", album.tracks.len(), if album.tracks.len() == 1 { "" } else { "s" }));
    facts.push(duration_text(&album.tracks));
    info.append(&gtk::Label::builder().label(facts.join(" · ")).xalign(0.0).css_classes(["dim-label"]).build());
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_margin_top(6);
    let play = gtk::Button::builder()
        .child(&adw::ButtonContent::builder().icon_name("media-playback-start-symbolic").label("Play").build())
        .css_classes(["pill", "suggested-action"])
        .build();
    let shuffle = gtk::Button::builder()
        .child(&adw::ButtonContent::builder().icon_name("media-playlist-shuffle-symbolic").label("Shuffle").build())
        .css_classes(["pill"])
        .build();
    buttons.append(&play);
    buttons.append(&shuffle);
    let tracks = album.tracks.clone();
    let add = super::playlists::add_button(app, move || super::playlists::track_entries(&tracks));
    add.add_css_class("circular");
    add.set_valign(gtk::Align::Center);
    buttons.append(&add);
    info.append(&buttons);
    head.append(&info);
    content.append(&head);

    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    let multi_disc = album.tracks.iter().any(|t| t.disc_no.unwrap_or(1) > 1);
    for t in &album.tracks {
        let row = adw::ActionRow::builder().title(glib::markup_escape_text(&t.title)).activatable(true).build();
        if t.artist != album.artist && !t.artist.is_empty() {
            row.set_subtitle(&glib::markup_escape_text(&t.artist));
        }
        let n = match (multi_disc, t.disc_no, t.track_no) {
            (true, Some(d), Some(n)) => format!("{d}.{n}"),
            (_, _, Some(n)) => n.to_string(),
            _ => String::new(),
        };
        let num = gtk::Label::builder().label(n).css_classes(["dim-label", "numeric"]).width_chars(3).xalign(1.0).build();
        row.add_prefix(&num);
        row.add_suffix(
            &gtk::Label::builder()
                .label(format_time(t.duration_ms as i64 * 1000))
                .css_classes(["dim-label", "numeric"])
                .build(),
        );
        let a = Rc::downgrade(app);
        let (t, r) = (t.clone(), row.clone());
        super::playlists::on_context_click(&row, move |x, y| {
            if let Some(a) = a.upgrade() {
                a.set_adding(super::playlists::track_entries(std::slice::from_ref(&t)));
                super::playlists::popup_at(&r, &super::playlists::context_menu(&a, None), x, y);
            }
        });
        list.append(&row);
    }
    let a = app.clone();
    let tracks = album.tracks.clone();
    list.connect_row_activated(move |_, row| a.play_tracks(&tracks, row.index() as usize));
    content.append(&list);

    let a = app.clone();
    let tracks = album.tracks.clone();
    play.connect_clicked(move |_| a.play_tracks(&tracks, 0));
    let a = app.clone();
    let tracks = album.tracks.clone();
    shuffle.connect_clicked(move |_| {
        let mut t = tracks.clone();
        shuffle_vec(&mut t);
        a.play_tracks(&t, 0);
    });

    let clamp = adw::Clamp::builder().maximum_size(820).child(&content).build();
    let scroller = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();
    page(title, "album", &scroller, None)
}

pub fn artist_page(app: &Rc<App>, name: &str, albums: &[Rc<Album>]) -> adw::NavigationPage {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(24);
    content.set_margin_bottom(24);
    content.set_margin_start(12);
    content.set_margin_end(12);
    let shown = if name.is_empty() { "Unknown Artist" } else { name };
    let all: Vec<Rc<Track>> = albums.iter().flat_map(|a| a.tracks.iter().cloned()).collect();
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    head.append(&gtk::Label::builder().label(shown).xalign(0.0).hexpand(true).wrap(true).css_classes(["title-1"]).build());
    let play = gtk::Button::builder()
        .child(&adw::ButtonContent::builder().icon_name("media-playback-start-symbolic").label("Play All").build())
        .css_classes(["pill", "suggested-action"])
        .valign(gtk::Align::Center)
        .build();
    head.append(&play);
    content.append(&head);
    let a = app.clone();
    let tracks = all.clone();
    play.connect_clicked(move |_| a.play_tracks(&tracks, 0));

    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    for al in albums {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(if al.title.is_empty() { "Unknown Album" } else { &al.title }))
            .subtitle(format!(
                "{}{} song{}",
                al.year.map(|y| format!("{y} · ")).unwrap_or_default(),
                al.tracks.len(),
                if al.tracks.len() == 1 { "" } else { "s" }
            ))
            .activatable(true)
            .build();
        let img = art::image(&app.art, al.art().as_deref(), 56);
        img.set_overflow(gtk::Overflow::Hidden);
        img.set_margin_top(6);
        img.set_margin_bottom(6);
        row.add_prefix(&img);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        list.append(&row);
    }
    let a = app.clone();
    let albums: Vec<Rc<Album>> = albums.to_vec();
    list.connect_row_activated(move |_, row| {
        if let Some(al) = albums.get(row.index() as usize) {
            a.pages.artists_nav.push(&album_page(&a, al));
        }
    });
    content.append(&list);
    let clamp = adw::Clamp::builder().maximum_size(820).child(&content).build();
    let scroller = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();
    page(shown, "artist", &scroller, None)
}

/// Rebuilds the bookmark rows.
pub fn refresh_stations(app: &Rc<App>) {
    let p = &app.pages;
    for r in p.station_rows.borrow_mut().drain(..) {
        p.stations.remove(&r);
    }
    let stations = app.library.borrow().stations();
    let mut rows = vec![];
    if stations.is_empty() {
        let r = adw::ActionRow::builder()
            .title("No bookmarks yet")
            .subtitle("Add one with +, or bookmark a stream while it plays")
            .build();
        r.add_css_class("dim-label");
        p.stations.add(&r);
        rows.push(r);
    }
    for s in stations {
        let r = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&s.name))
            .subtitle(glib::markup_escape_text(&s.url))
            .subtitle_lines(1)
            .activatable(true)
            .build();
        r.add_prefix(&gtk::Image::from_icon_name("network-wireless-symbolic"));
        let edit = gtk::Button::from_icon_name("document-edit-symbolic");
        edit.add_css_class("flat");
        edit.set_valign(gtk::Align::Center);
        edit.set_tooltip_text(Some("Edit Bookmark"));
        let a = app.clone();
        let st = s.clone();
        edit.connect_clicked(move |_| super::dialogs::edit_station(&a, Some(st.clone())));
        r.add_suffix(&edit);
        let a = app.clone();
        let st: Station = s.clone();
        r.connect_activated(move |_| a.play_items(vec![Item::station(&st)], 0));
        p.stations.add(&r);
        rows.push(r);
    }
    p.station_rows.replace(rows);
}

/// Rebuilds the queue list, marking the item being heard.
pub fn refresh_queue(app: &Rc<App>) {
    let list = &app.pages.queue_list;
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
    let q = app.queue.borrow();
    app.pages.queue_stack.set_visible_child_name(if q.items.is_empty() { "empty" } else { "content" });
    let heard = app.heard_index.get();
    for (i, item) in q.items.iter().enumerate() {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&item.title()))
            .subtitle(glib::markup_escape_text(&item.subtitle()))
            .subtitle_lines(1)
            .activatable(true)
            .build();
        let icon = gtk::Image::from_icon_name(if Some(i) == heard {
            "media-playback-start-symbolic"
        } else if item.is_stream() {
            "network-wireless-symbolic"
        } else {
            "audio-x-generic-symbolic"
        });
        if Some(i) == heard {
            icon.add_css_class("accent");
            row.add_css_class("playing");
        }
        row.add_prefix(&icon);
        if let Some(d) = item.duration_us() {
            row.add_suffix(&gtk::Label::builder().label(format_time(d)).css_classes(["dim-label", "numeric"]).build());
        }
        list.append(&row);
    }
    drop(q);
    if !app.queue_wired.replace(true) {
        let a = app.clone();
        list.connect_row_activated(move |_, row| {
            let items = a.queue.borrow().items.clone();
            a.play_items(items, row.index() as usize);
        });
    }
}

pub fn shuffle_vec<T>(v: &mut [T]) {
    // xorshift seeded from the clock: plenty for shuffling a playlist.
    let mut x = (crate::engine::output::monotonic_us() as u64) | 1;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}
