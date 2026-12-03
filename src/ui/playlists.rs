//! Playlists: the Playlists section, a page for each playlist (play,
//! reorder by dragging or from a row's menu, remove with undo, rename,
//! export, delete), and the "Add to Playlist" menus used across the app.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use super::App;
use super::nowplaying::format_time;
use super::pages::{page, shuffle_vec};
use crate::library::{Entry, Playlist, Track};
use crate::queue::{Item, Source};

/// The Playlists section's widgets.
pub struct Section {
    pub nav: adw::NavigationView,
    pub list: gtk::ListBox,
    pub stack: gtk::Stack,
}

/// The playlist page being shown, to refresh it after changes.
pub struct View {
    pub id: i64,
    page: adw::NavigationPage,
    title: gtk::Label,
    facts: gtk::Label,
    list: gtk::ListBox,
    stack: gtk::Stack,
    play: gtk::Button,
    shuffle: gtk::Button,
}

pub fn section() -> Section {
    let new_button = gtk::Button::from_icon_name("list-add-symbolic");
    new_button.set_tooltip_text(Some("New Playlist"));
    new_button.set_action_name(Some("app.playlist-new"));
    let header = adw::HeaderBar::new();
    header.pack_start(&new_button);

    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_valign(gtk::Align::Start);
    let clamp = adw::Clamp::builder().maximum_size(720).child(&list).build();
    clamp.set_margin_top(18);
    clamp.set_margin_bottom(18);
    clamp.set_margin_start(12);
    clamp.set_margin_end(12);
    let scroller = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();

    let b = gtk::Button::with_label("New Playlist");
    b.set_action_name(Some("app.playlist-new"));
    b.add_css_class("pill");
    b.add_css_class("suggested-action");
    b.set_halign(gtk::Align::Center);
    let empty = adw::StatusPage::builder()
        .icon_name("view-list-bullet-symbolic")
        .title("No Playlists")
        .description("Make one here, or right-click songs anywhere and choose Add to Playlist.")
        .child(&b)
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&scroller, Some("content"));
    stack.add_named(&empty, Some("empty"));

    let nav = adw::NavigationView::new();
    nav.add(&page("Playlists", "playlists", &stack, Some(&header)));
    Section { nav, list, stack }
}

/// Forgets the playlist page once it is closed.
pub fn wire(app: &Rc<App>) {
    let a = Rc::downgrade(app);
    app.pages.playlists.nav.connect_popped(move |_, popped| {
        if let Some(a) = a.upgrade()
            && a.playlist_view.borrow().as_ref().is_some_and(|v| &v.page == popped)
        {
            a.playlist_view.replace(None);
        }
    });
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// "12 songs · 48 min"
fn summary(app: &App, entries: &[Entry]) -> String {
    let lib = app.tracks_by_path.borrow();
    let ms: u64 = entries
        .iter()
        .filter_map(|e| match e {
            Entry::Track(p) => lib.get(p).map(|t| t.duration_ms),
            Entry::Stream { .. } => None,
        })
        .sum();
    let min = ms / 60_000;
    let mut parts = vec![plural(entries.len(), "song")];
    if min > 0 {
        parts.push(if min >= 60 { format!("{} h {} min", min / 60, min % 60) } else { format!("{min} min") });
    }
    parts.join(" · ")
}

/// Rebuilds the Playlists section, and the open playlist's page.
pub fn refresh(app: &Rc<App>) {
    let s = &app.pages.playlists;
    while let Some(c) = s.list.first_child() {
        s.list.remove(&c);
    }
    let lists = app.library.borrow().playlists();
    s.stack.set_visible_child_name(if lists.is_empty() { "empty" } else { "content" });
    for pl in lists {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&pl.name))
            .subtitle(summary(app, &pl.entries))
            .activatable(true)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("view-list-bullet-symbolic"));
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let a = app.clone();
        row.connect_activated(move |_| open(&a, pl.id));
        s.list.append(&row);
    }
    let open_id = app.playlist_view.borrow().as_ref().map(|v| v.id);
    if let Some(id) = open_id {
        match app.library.borrow().playlist(id) {
            Some(pl) => fill(app, &pl),
            None => {
                app.playlist_view.replace(None);
            }
        }
    }
}

/// Opens a playlist's page.
pub fn open(app: &Rc<App>, id: i64) {
    let Some(pl) = app.library.borrow().playlist(id) else { return };
    let view = build(app, id);
    app.pages.playlists.nav.push(&view.page);
    app.playlist_view.replace(Some(view));
    fill(app, &pl);
}

fn build(app: &Rc<App>, id: i64) -> View {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(24);
    content.set_margin_bottom(24);
    content.set_margin_start(12);
    content.set_margin_end(12);

    let info = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let title = gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["title-1"]).build();
    let facts = gtk::Label::builder().xalign(0.0).css_classes(["dim-label"]).build();
    info.append(&title);
    info.append(&facts);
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
    info.append(&buttons);
    content.append(&info);

    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    let empty = adw::StatusPage::builder()
        .icon_name("view-list-bullet-symbolic")
        .title("Empty Playlist")
        .description("Right-click songs in Songs or on an album, or use Add to Playlist on an album or the song playing.")
        .build();
    empty.add_css_class("compact");
    let stack = gtk::Stack::builder().vhomogeneous(false).build();
    list.set_valign(gtk::Align::Start);
    stack.add_named(&list, Some("content"));
    stack.add_named(&empty, Some("empty"));
    content.append(&stack);

    // Row actions (from each row's menu): pl.up / pl.down / pl.remove (index).
    let group = gio::SimpleActionGroup::new();
    for name in ["up", "down", "remove"] {
        let act = gio::SimpleAction::new(name, Some(glib::VariantTy::UINT32));
        let a = app.clone();
        let name = name.to_string();
        act.connect_activate(move |_, v| {
            let Some(i) = v.and_then(|v| v.get::<u32>()) else { return };
            let i = i as usize;
            match name.as_str() {
                "up" if i > 0 => move_entry(&a, id, i, i - 1),
                "down" => move_entry(&a, id, i, i + 1),
                "remove" => remove_entry(&a, id, i),
                _ => {}
            }
        });
        group.add_action(&act);
    }
    content.insert_action_group("pl", Some(&group));

    let menu = gio::Menu::new();
    menu.append(Some("_Rename…"), Some("pl.rename"));
    menu.append(Some("_Export as M3U…"), Some("pl.export"));
    let danger = gio::Menu::new();
    danger.append(Some("_Delete Playlist"), Some("pl.delete"));
    menu.append_section(None, &danger);
    let more = gtk::MenuButton::builder().icon_name("view-more-symbolic").menu_model(&menu).tooltip_text("Playlist Menu").build();
    let header = adw::HeaderBar::new();
    header.pack_end(&more);
    let page_group = gio::SimpleActionGroup::new();
    let a = app.clone();
    let act = gio::SimpleAction::new("rename", None);
    act.connect_activate(move |_, _| rename(&a, id));
    page_group.add_action(&act);
    let a = app.clone();
    let act = gio::SimpleAction::new("export", None);
    act.connect_activate(move |_, _| export(&a, id));
    page_group.add_action(&act);
    let a = app.clone();
    let act = gio::SimpleAction::new("delete", None);
    act.connect_activate(move |_, _| delete(&a, id));
    page_group.add_action(&act);
    header.insert_action_group("pl", Some(&page_group));

    let a = app.clone();
    play.connect_clicked(move |_| play_from(&a, id, 0, false));
    let a = app.clone();
    shuffle.connect_clicked(move |_| play_from(&a, id, 0, true));
    let a = app.clone();
    list.connect_row_activated(move |_, row| play_from(&a, id, row.index() as usize, false));

    let clamp = adw::Clamp::builder().maximum_size(820).child(&content).build();
    let scroller = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();
    let page = page("Playlist", "playlist", &scroller, Some(&header));
    View { id, page, title, facts, list, stack, play, shuffle }
}

/// Shows `pl` in the open playlist page.
fn fill(app: &Rc<App>, pl: &Playlist) {
    let view = app.playlist_view.borrow();
    let Some(v) = view.as_ref().filter(|v| v.id == pl.id) else { return };
    v.page.set_title(&pl.name);
    v.title.set_text(&pl.name);
    v.facts.set_text(&summary(app, &pl.entries));
    v.play.set_sensitive(!pl.entries.is_empty());
    v.shuffle.set_sensitive(!pl.entries.is_empty());
    v.stack.set_visible_child_name(if pl.entries.is_empty() { "empty" } else { "content" });
    while let Some(c) = v.list.first_child() {
        v.list.remove(&c);
    }
    let lib = app.tracks_by_path.borrow();
    let n = pl.entries.len();
    for (i, e) in pl.entries.iter().enumerate() {
        let row = adw::ActionRow::builder().activatable(true).subtitle_lines(1).build();
        match e {
            Entry::Track(p) => match lib.get(p) {
                Some(t) => {
                    row.set_title(&glib::markup_escape_text(&t.title));
                    row.set_subtitle(&glib::markup_escape_text(&track_subtitle(t)));
                    row.add_suffix(
                        &gtk::Label::builder()
                            .label(format_time(t.duration_ms as i64 * 1000))
                            .css_classes(["dim-label", "numeric"])
                            .build(),
                    );
                }
                None => {
                    let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into());
                    row.set_title(&glib::markup_escape_text(&name));
                    row.set_subtitle(&glib::markup_escape_text(&format!("Missing: {}", p.display())));
                    row.set_activatable(false);
                    row.add_css_class("dim-label");
                }
            },
            Entry::Stream { name, url } => {
                row.set_title(&glib::markup_escape_text(name));
                row.set_subtitle(&glib::markup_escape_text(url));
                row.add_suffix(&gtk::Image::from_icon_name("network-wireless-symbolic"));
            }
        }
        let handle = gtk::Image::from_icon_name("list-drag-handle-symbolic");
        handle.add_css_class("drag-handle");
        handle.set_tooltip_text(Some("Drag to Move"));
        row.add_prefix(&handle);

        let menu = gio::Menu::new();
        if i > 0 {
            menu.append_item(&target_item("Move _Up", "pl.up", i));
        }
        if i + 1 < n {
            menu.append_item(&target_item("Move _Down", "pl.down", i));
        }
        let remove = gio::Menu::new();
        remove.append_item(&target_item("_Remove from Playlist", "pl.remove", i));
        menu.append_section(None, &remove);
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .tooltip_text("Song Menu")
            .css_classes(["flat"])
            .build();
        row.add_suffix(&more);
        // Right-click opens the same menu.
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let m = more.clone();
        click.connect_pressed(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            m.popup();
        });
        row.add_controller(click);

        drag_to_reorder(app, pl.id, &row, i);
        v.list.append(&row);
    }
}

fn target_item(label: &str, action: &str, i: usize) -> gio::MenuItem {
    let item = gio::MenuItem::new(Some(label), None);
    item.set_action_and_target_value(Some(action), Some(&(i as u32).to_variant()));
    item
}

fn track_subtitle(t: &Track) -> String {
    match (t.artist.is_empty(), t.album.is_empty()) {
        (false, false) => format!("{} — {}", t.artist, t.album),
        (false, true) => t.artist.clone(),
        (true, false) => t.album.clone(),
        (true, true) => String::new(),
    }
}

/// Rows can be dragged onto other rows to move them there.
fn drag_to_reorder(app: &Rc<App>, id: i64, row: &adw::ActionRow, index: usize) {
    let source = gtk::DragSource::new();
    source.set_actions(gdk::DragAction::MOVE);
    source.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&(index as u32).to_value())));
    let r = row.clone();
    source.connect_drag_begin(move |_, drag| {
        let icon = gtk::DragIcon::for_drag(drag);
        let label = gtk::Label::builder().label(r.title()).css_classes(["heading"]).build();
        label.set_margin_start(12);
        label.set_margin_end(12);
        label.set_margin_top(8);
        label.set_margin_bottom(8);
        let frame = gtk::Frame::builder().child(&label).css_classes(["card"]).build();
        icon.set_child(Some(&frame));
    });
    row.add_controller(source);

    let target = gtk::DropTarget::new(u32::static_type(), gdk::DragAction::MOVE);
    let a = app.clone();
    target.connect_drop(move |_, v, _, _| {
        let Ok(from) = v.get::<u32>() else { return false };
        move_entry(&a, id, from as usize, index);
        true
    });
    let r = row.clone();
    target.connect_enter(move |_, _, _| {
        r.add_css_class("drop-here");
        gdk::DragAction::MOVE
    });
    let r = row.clone();
    target.connect_leave(move |_| r.remove_css_class("drop-here"));
    row.add_controller(target);
}

fn edit(app: &Rc<App>, id: i64, f: impl FnOnce(&mut Vec<Entry>)) -> Option<Vec<Entry>> {
    let pl = app.library.borrow().playlist(id)?;
    let before = pl.entries.clone();
    let mut entries = pl.entries;
    f(&mut entries);
    if entries == before {
        return None;
    }
    if let Err(e) = app.library.borrow().set_entries(id, &entries) {
        app.toast(&format!("Couldn't change the playlist: {e}"));
        return None;
    }
    refresh(app);
    Some(before)
}

pub fn move_entry(app: &Rc<App>, id: i64, from: usize, to: usize) {
    edit(app, id, |e| {
        if from < e.len() && to < e.len() {
            let x = e.remove(from);
            e.insert(to, x);
        }
    });
}

pub fn remove_entry(app: &Rc<App>, id: i64, index: usize) {
    let mut removed = None;
    let Some(before) = edit(app, id, |e| {
        if index < e.len() {
            removed = Some(e.remove(index));
        }
    }) else {
        return;
    };
    let name = removed.map(|e| entry_title(app, &e)).unwrap_or_default();
    let toast = adw::Toast::builder().title(format!("Removed “{name}”")).button_label("Undo").build();
    let a = app.clone();
    toast.connect_button_clicked(move |_| {
        let _ = a.library.borrow().set_entries(id, &before);
        refresh(&a);
    });
    app.add_toast(toast);
}

fn entry_title(app: &App, e: &Entry) -> String {
    match e {
        Entry::Track(p) => app
            .tracks_by_path
            .borrow()
            .get(p)
            .map(|t| t.title.clone())
            .unwrap_or_else(|| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        Entry::Stream { name, .. } => name.clone(),
    }
}

/// The queue items for a playlist's entries (songs that are gone left out),
/// and where entry `start` ends up among them.
fn items(app: &App, entries: &[Entry], start: usize) -> (Vec<Rc<Item>>, usize) {
    let lib = app.tracks_by_path.borrow();
    let mut out = vec![];
    let mut at = 0;
    for (i, e) in entries.iter().enumerate() {
        if i == start {
            at = out.len();
        }
        match e {
            Entry::Track(p) => {
                if let Some(t) = lib.get(p) {
                    out.push(Item::track(t.clone()));
                }
            }
            Entry::Stream { name, url } => out.push(Item::stream(name, url)),
        }
    }
    (out, at)
}

pub fn play_from(app: &Rc<App>, id: i64, start: usize, shuffle: bool) {
    let Some(pl) = app.library.borrow().playlist(id) else { return };
    let (mut items, at) = items(app, &pl.entries, start);
    if items.is_empty() {
        app.toast("None of this playlist's songs are in the library");
        return;
    }
    if shuffle {
        shuffle_vec(&mut items);
        app.play_items(items, 0);
    } else {
        let at = at.min(items.len() - 1);
        app.play_items(items, at);
    }
}

/// What a queue item is in a playlist.
pub fn entry_for(item: &Item) -> Entry {
    match &item.source {
        Source::Track(t) => Entry::Track(t.path.clone()),
        Source::Stream { name, url } => {
            let name = if name.contains("://") { item.title() } else { name.clone() };
            Entry::Stream { name, url: url.clone() }
        }
    }
}

pub fn track_entries(tracks: &[Rc<Track>]) -> Vec<Entry> {
    tracks.iter().map(|t| Entry::Track(t.path.clone())).collect()
}

// ----- Adding ---------------------------------------------------------------

/// The "Add to Playlist" menu: a new playlist, or one of the existing ones.
/// What it adds is whatever was last handed to `App::set_adding`.
pub fn add_menu(app: &App) -> gio::Menu {
    let menu = gio::Menu::new();
    let top = gio::Menu::new();
    top.append(Some("_New Playlist…"), Some("app.playlist-new-with"));
    menu.append_section(None, &top);
    let lists = gio::Menu::new();
    for pl in app.library.borrow().playlists() {
        let item = gio::MenuItem::new(Some(&pl.name.replace('_', "__")), None);
        item.set_action_and_target_value(Some("app.playlist-add"), Some(&pl.id.to_variant()));
        lists.append_item(&item);
    }
    menu.append_section(None, &lists);
    menu
}

/// The same menu, under its own heading (for right-click menus).
pub fn context_menu(app: &App, play_label: Option<&str>) -> gio::Menu {
    let menu = gio::Menu::new();
    if let Some(l) = play_label {
        let play = gio::Menu::new();
        play.append(Some(l), Some("app.play-adding"));
        menu.append_section(None, &play);
    }
    menu.append_submenu(Some("_Add to Playlist"), &add_menu(app));
    menu
}

/// A menu button that offers `add_menu` for whatever `what` returns.
pub fn add_button(app: &Rc<App>, what: impl Fn() -> Vec<Entry> + 'static) -> gtk::MenuButton {
    let b = gtk::MenuButton::builder().icon_name("list-add-symbolic").tooltip_text("Add to Playlist").build();
    let a = Rc::downgrade(app);
    b.set_create_popup_func(move |b| {
        if let Some(a) = a.upgrade() {
            a.set_adding(what());
            b.set_menu_model(Some(&add_menu(&a)));
        }
    });
    b
}

/// Pops up `menu` at (x, y) in `widget`.
pub fn popup_at(widget: &impl IsA<gtk::Widget>, menu: &gio::Menu, x: f64, y: f64) {
    let pop = gtk::PopoverMenu::from_model(Some(menu));
    pop.set_parent(widget);
    pop.set_has_arrow(false);
    pop.set_halign(gtk::Align::Start);
    pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    pop.connect_closed(|p| {
        // After an item's action has run.
        let p = p.clone();
        glib::idle_add_local_once(move || p.unparent());
    });
    pop.popup();
}

/// Right-click and long-press on `widget` call `f` with the position.
pub fn on_context_click(widget: &impl IsA<gtk::Widget>, f: impl Fn(f64, f64) + 'static) {
    let f = Rc::new(f);
    let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
    let g = f.clone();
    click.connect_pressed(move |c, _, x, y| {
        c.set_state(gtk::EventSequenceState::Claimed);
        g(x, y);
    });
    widget.add_controller(click);
    let press = gtk::GestureLongPress::builder().touch_only(true).build();
    press.connect_pressed(move |_, x, y| f(x, y));
    widget.add_controller(press);
}

// ----- Dialogs --------------------------------------------------------------

/// Asks for a playlist name, then calls `done` with it.
pub fn ask_name(app: &Rc<App>, heading: &str, initial: &str, ok: &str, done: impl Fn(String) + 'static) {
    let dialog = adw::AlertDialog::new(Some(heading), None);
    let group = adw::PreferencesGroup::new();
    let name = adw::EntryRow::builder().title("Name").text(initial).activates_default(true).build();
    group.add(&name);
    dialog.set_extra_child(Some(&group));
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("ok", ok);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");
    let d = dialog.clone();
    let check = move |e: &adw::EntryRow| d.set_response_enabled("ok", !e.text().trim().is_empty());
    check(&name);
    name.connect_changed(check);
    let n = name.clone();
    dialog.connect_response(None, move |_, r| {
        if r == "ok" {
            done(n.text().trim().to_string());
        }
    });
    dialog.present(Some(&app.window));
    name.grab_focus();
}

/// A name not yet taken: "Playlist 3".
pub fn fresh_name(app: &App, base: &str) -> String {
    let taken: Vec<String> = app.library.borrow().playlists().into_iter().map(|p| p.name.to_lowercase()).collect();
    if !taken.contains(&base.to_lowercase()) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base} {n}")).find(|n| !taken.contains(&n.to_lowercase())).unwrap()
}

/// Makes a playlist of `entries`, after asking for its name.
pub fn new_playlist(app: &Rc<App>, entries: Vec<Entry>, base: &str) {
    let initial = fresh_name(app, base);
    let a = app.clone();
    ask_name(app, "New Playlist", &initial, "Create", move |name| {
        create(&a, &name, &entries, entries.is_empty());
    });
}

/// Makes a playlist; opens it if `show`.
pub fn create(app: &Rc<App>, name: &str, entries: &[Entry], show: bool) -> Option<i64> {
    let r = app.library.borrow().create_playlist(name, entries);
    match r {
        Ok(id) => {
            refresh(app);
            if show {
                app.select_section("playlists");
                open(app, id);
            } else {
                app.toast(&format!("Made “{name}” with {}", plural(entries.len(), "song")));
            }
            Some(id)
        }
        Err(e) => {
            app.toast(&format!("Couldn't make the playlist: {e}"));
            None
        }
    }
}

pub fn add(app: &Rc<App>, id: i64, entries: &[Entry]) {
    if entries.is_empty() {
        return;
    }
    let Some(pl) = app.library.borrow().playlist(id) else { return };
    if edit(app, id, |e| e.extend_from_slice(entries)).is_some() {
        app.toast(&format!("Added {} to “{}”", plural(entries.len(), "song"), pl.name));
    }
}

pub fn rename(app: &Rc<App>, id: i64) {
    let Some(pl) = app.library.borrow().playlist(id) else { return };
    let a = app.clone();
    ask_name(app, "Rename Playlist", &pl.name, "Rename", move |name| {
        if let Err(e) = a.library.borrow().rename_playlist(id, &name) {
            a.toast(&format!("Couldn't rename the playlist: {e}"));
        }
        refresh(&a);
    });
}

pub fn delete(app: &Rc<App>, id: i64) {
    let Some(pl) = app.library.borrow().playlist(id) else { return };
    let dialog = adw::AlertDialog::new(
        Some("Delete Playlist?"),
        Some(&format!("“{}” will be deleted. The songs in it stay in your library.", pl.name)),
    );
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("delete", "Delete");
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_close_response("cancel");
    let a = app.clone();
    dialog.connect_response(None, move |_, r| {
        if r != "delete" {
            return;
        }
        if let Err(e) = a.library.borrow().delete_playlist(id) {
            a.toast(&format!("Couldn't delete the playlist: {e}"));
            return;
        }
        a.playlist_view.replace(None);
        a.pages.playlists.nav.pop_to_tag("playlists");
        refresh(&a);
        a.toast(&format!("Deleted “{}”", pl.name));
    });
    dialog.present(Some(&app.window));
}

/// The playlist as an extended M3U file.
pub fn m3u(app: &App, entries: &[Entry]) -> String {
    let lib = app.tracks_by_path.borrow();
    let mut out = String::from("#EXTM3U\n");
    for e in entries {
        match e {
            Entry::Track(p) => {
                if let Some(t) = lib.get(p) {
                    let who = if t.artist.is_empty() { String::new() } else { format!("{} - ", t.artist) };
                    out.push_str(&format!("#EXTINF:{},{who}{}\n", t.duration_ms / 1000, t.title));
                }
                out.push_str(&format!("{}\n", p.display()));
            }
            Entry::Stream { name, url } => out.push_str(&format!("#EXTINF:-1,{name}\n{url}\n")),
        }
    }
    out
}

fn export(app: &Rc<App>, id: i64) {
    let Some(pl) = app.library.borrow().playlist(id) else { return };
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("M3U Playlists"));
    filter.add_suffix("m3u8");
    filter.add_suffix("m3u");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title("Export Playlist")
        .initial_name(format!("{}.m3u8", pl.name.replace('/', "-")))
        .filters(&filters)
        .build();
    let a = app.clone();
    dialog.save(Some(&app.window), None::<&gio::Cancellable>, move |r| {
        let Ok(file) = r else { return };
        let text = m3u(&a, &pl.entries);
        let a2 = a.clone();
        file.replace_contents_async(
            text.into_bytes(),
            None,
            false,
            gio::FileCreateFlags::REPLACE_DESTINATION,
            None::<&gio::Cancellable>,
            move |r| match r {
                Ok(_) => a2.toast("Playlist exported"),
                Err((_, e)) => a2.toast(&format!("Couldn't export the playlist: {e}")),
            },
        );
    });
}
