//! Dialogs: editing stream bookmarks, and preferences (music folders).

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use super::App;
use crate::library::Station;

/// Adds (station None) or edits a bookmark.
pub fn edit_station(app: &Rc<App>, station: Option<Station>) {
    let editing = station.is_some();
    let dialog = adw::AlertDialog::new(Some(if editing { "Edit Bookmark" } else { "Add Bookmark" }), None);
    let group = adw::PreferencesGroup::new();
    let name = adw::EntryRow::builder().title("Name").build();
    let url = adw::EntryRow::builder().title("Stream URL").input_purpose(gtk::InputPurpose::Url).build();
    if let Some(s) = &station {
        name.set_text(&s.name);
        url.set_text(&s.url);
    }
    group.add(&name);
    group.add(&url);
    dialog.set_extra_child(Some(&group));
    dialog.add_response("cancel", "Cancel");
    if editing {
        dialog.add_response("delete", "Delete");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    }
    dialog.add_response("save", if editing { "Save" } else { "Add" });
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response("cancel");

    let check = {
        let (dialog, name, url) = (dialog.clone(), name.clone(), url.clone());
        move || {
            let ok = !name.text().trim().is_empty() && url.text().contains("://");
            dialog.set_response_enabled("save", ok);
        }
    };
    check();
    let c = check.clone();
    name.connect_changed(move |_| c());
    url.connect_changed(move |_| check());

    let a = app.clone();
    dialog.connect_response(None, move |_, resp| {
        let lib = a.library.borrow();
        let result = match (resp, &station) {
            ("save", Some(s)) => lib.update_station(&Station {
                name: name.text().trim().to_string(),
                url: url.text().trim().to_string(),
                ..s.clone()
            }),
            ("save", None) => lib.add_station(name.text().trim(), url.text().trim()).map(|_| ()),
            ("delete", Some(s)) => lib.remove_station(s.id),
            _ => return,
        };
        drop(lib);
        if let Err(e) = result {
            a.toast(&format!("Couldn't save the bookmark: {e}"));
        }
        super::pages::refresh_stations(&a);
        a.update_bookmark_button();
    });
    dialog.present(Some(&app.window));
}

pub fn preferences(app: &Rc<App>) {
    let dialog = adw::PreferencesDialog::new();
    dialog.set_title("Preferences");
    let page = adw::PreferencesPage::builder().title("Library").icon_name("folder-music-symbolic").build();
    let add = gtk::Button::from_icon_name("list-add-symbolic");
    add.add_css_class("flat");
    add.set_tooltip_text(Some("Add Folder"));
    add.set_action_name(Some("app.add-folder"));
    let group = adw::PreferencesGroup::builder()
        .title("Music Folders")
        .description("Muzik looks for music in these folders and keeps the library up to date with them")
        .header_suffix(&add)
        .build();
    page.add(&group);
    let rescan_group = adw::PreferencesGroup::new();
    let rescan = adw::ButtonRow::builder().title("Rescan Library").start_icon_name("view-refresh-symbolic").build();
    rescan.set_action_name(Some("app.rescan"));
    rescan_group.add(&rescan);
    page.add(&rescan_group);
    let covers_group = adw::PreferencesGroup::builder().title("Covers").build();
    let online = adw::SwitchRow::builder()
        .title("Find Missing Covers Online")
        .subtitle(
            "Albums without a cover are looked up on MusicBrainz and the Cover Art Archive, \
             and the songs internet radio plays on Apple's iTunes search",
        )
        .active(app.settings.borrow().online_covers)
        .build();
    let a = app.clone();
    online.connect_active_notify(move |row| {
        a.settings.borrow_mut().online_covers = row.is_active();
        a.save_settings();
        if row.is_active() {
            a.look_for_covers();
        }
    });
    covers_group.add(&online);
    page.add(&covers_group);
    dialog.add(&page);

    let rows: Rows = Default::default();
    let fill: Rc<dyn Fn()> = {
        let (app, group, rows) = (app.clone(), group.clone(), rows.clone());
        Rc::new(move || fill_folders(&app, &group, &rows))
    };
    fill();
    app.folders_changed.replace(Some(fill.clone()));
    let a = app.clone();
    dialog.connect_closed(move |_| {
        a.folders_changed.replace(None);
    });
    dialog.present(Some(&app.window));
}

type Rows = Rc<std::cell::RefCell<Vec<adw::ActionRow>>>;

fn fill_folders(app: &Rc<App>, group: &adw::PreferencesGroup, rows: &Rows) {
    for r in rows.borrow_mut().drain(..) {
        group.remove(&r);
    }
    let folders = app.settings.borrow().folders.clone();
    if folders.is_empty() {
        let r = adw::ActionRow::builder().title("No folders yet").build();
        r.add_css_class("dim-label");
        group.add(&r);
        rows.borrow_mut().push(r);
    }
    for f in folders {
        let r = adw::ActionRow::builder()
            .title(glib::markup_escape_text(
                &f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            ))
            .subtitle(glib::markup_escape_text(&f.to_string_lossy()))
            .build();
        r.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
        let del = gtk::Button::from_icon_name("user-trash-symbolic");
        del.add_css_class("flat");
        del.set_valign(gtk::Align::Center);
        del.set_tooltip_text(Some("Remove From Library"));
        let (a, g, rs) = (app.clone(), group.clone(), rows.clone());
        del.connect_clicked(move |_| {
            a.settings.borrow_mut().folders.retain(|x| x != &f);
            a.save_settings();
            a.rescan();
            fill_folders(&a, &g, &rs);
        });
        r.add_suffix(&del);
        group.add(&r);
        rows.borrow_mut().push(r);
    }
}

pub fn add_folder(app: &Rc<App>) {
    let fd = gtk::FileDialog::builder().title("Add Music Folder").modal(true).build();
    let a = app.clone();
    fd.select_folder(Some(&app.window), None::<&gio::Cancellable>, move |res| {
        let Ok(file) = res else { return };
        let Some(path) = file.path() else {
            a.toast("Muzik can only use local folders");
            return;
        };
        {
            let mut s = a.settings.borrow_mut();
            if s.folders.contains(&path) {
                return;
            }
            s.folders.push(path);
        }
        a.save_settings();
        a.rescan();
        if let Some(f) = a.folders_changed.borrow().as_ref() {
            f();
        }
    });
}
