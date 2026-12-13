//! The profile editor (docs/UI_FEEDBACK_2026-12-12.md 1.6): every tagging setting of a profile, copy between
//! profiles, new, rename and delete. A profile belongs to the libraries (and folders) that use it, so editing it
//! changes all of them; the page says which.
//!
//! The whole `[profiles.<name>]` table is written on every change, so what the page shows is what is in effect.
//! Profiles are plain config; there is no import or export.
//!
//! STATUS: done. Profiles from config.toml are listed and editable; deleting one marks it `deleted` in the overrides. The pure rules are in
//! `melatonin_core::profile` and `config` and are tested there; the pages are checked by running the settings.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use melatonin_core::config::{Config, DEFAULT_PROFILE};
use melatonin_core::profile::{
    Id3v23Policy, MultiValueStyle, NumberingLayout, Profile, Section, UntaggedMode, copy_sections,
};

use super::chiplist;
use super::dialogs;
use super::settings::{Writer, libraries_item};

/// The profile as the config has it, or a copy of the default one for a name that is not defined yet.
pub fn base_profile(cfg: &Config, name: &str) -> Profile {
    cfg.profiles
        .get(name)
        .cloned()
        .unwrap_or_else(|| cfg.profile_named(DEFAULT_PROFILE))
}

/// Names of all profiles, `default` first.
pub fn profile_names(cfg: &Config) -> Vec<String> {
    let mut names = vec![DEFAULT_PROFILE.to_owned()];
    names.extend(cfg.profiles.keys().filter(|k| *k != DEFAULT_PROFILE).cloned());
    for lib in cfg.libraries_resolved() {
        for n in std::iter::once(&lib.profile).chain(lib.folder_profiles.values()) {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
    }
    names
}

/// Why `name` cannot be a profile name, or `None` if it can.
pub fn name_problem(cfg: &Config, name: &str) -> Option<&'static str> {
    let n = name.trim();
    if n.is_empty() {
        Some("Give the profile a name.")
    } else if !n.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-')) {
        Some("Use letters, numbers, spaces, - and _ in a profile name.")
    } else if profile_names(cfg).iter().any(|p| p.eq_ignore_ascii_case(n)) {
        Some("A profile with this name exists.")
    } else {
        None
    }
}

const STYLES: [&str; 3] = [
    "Separate entries",
    "Joined into one entry",
    "Joined, plus an ARTISTS list",
];

fn style_index(s: MultiValueStyle) -> u32 {
    match s {
        MultiValueStyle::Separate => 0,
        MultiValueStyle::Joined => 1,
        MultiValueStyle::JoinedWithList => 2,
    }
}

fn style_at(i: u32) -> MultiValueStyle {
    match i {
        0 => MultiValueStyle::Separate,
        1 => MultiValueStyle::Joined,
        _ => MultiValueStyle::JoinedWithList,
    }
}

type Edit = Rc<dyn Fn(&dyn Fn(&mut Profile))>;
type Redraw = Rc<dyn Fn()>;
type IdSetter = fn(&mut melatonin_core::profile::FieldIds, Option<String>);

fn combo(title: &str, subtitle: &str, items: &[&str], selected: u32, on: impl Fn(u32) + 'static) -> adw::ComboRow {
    let row = adw::ComboRow::builder()
        .title(title)
        .subtitle(subtitle)
        .model(&gtk::StringList::new(items))
        .selected(selected)
        .build();
    super::readable::combo_row(&row);
    row.connect_selected_notify(move |r| on(r.selected()));
    row
}

fn toggle(title: &str, subtitle: &str, on: bool, f: impl Fn(bool) + 'static) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .title(title)
        .subtitle(subtitle)
        .active(on)
        .build();
    row.connect_active_notify(move |r| f(r.is_active()));
    row
}

fn spin(title: &str, range: (f64, f64), value: u32, f: impl Fn(u32) + 'static) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(range.0, range.1, 1.0);
    row.set_title(title);
    row.set_value(f64::from(value));
    row.connect_value_notify(move |r| f(r.value() as u32));
    row
}

fn entry(title: &str, text: &str, f: impl Fn(String) + 'static) -> adw::EntryRow {
    let row = adw::EntryRow::builder()
        .title(title)
        .text(text)
        .show_apply_button(true)
        .build();
    row.connect_apply(move |r| f(r.text().to_string()));
    row
}

/// The split-separator chips of profile `name` for the main settings page. It reads the profile fresh on every
/// change, so it never overwrites what the profile page saved.
pub fn split_row(w: &Writer, name: &str) -> adw::PreferencesRow {
    let start = base_profile(&w.state.borrow().config, name);
    let (w, name) = (w.clone(), name.to_owned());
    chiplist::row(
        "Split one tag into several artists",
        "Some files put several names in one tag, like “aldn; glaive”. These characters split such a value into \
         separate names. Your files are not changed. “&”, “/” and “,” are not on the list because real names \
         contain them. Changing this reads the files again.",
        &start.split_separators,
        false,
        move |v| {
            let mut p = base_profile(&w.state.borrow().config, &name);
            p.split_separators = v;
            w.set(&["profiles", &name], p.to_toml_item());
        },
    )
}

/// Remove profile `name`. One that config.toml also defines cannot be removed from the override file, so it is
/// marked `deleted = true` there (the config file itself is never written).
fn forget(w: &Writer, name: &str) {
    w.remove(&["profiles", name]);
    if w.state.borrow().config.profiles.contains_key(name) {
        w.set(&["profiles", name, "deleted"], toml_edit::value(true));
    }
}

/// Your own fields: a name and the native id the field has in each tag format. A field is shown in the tag
/// editor once its name is in "Fields shown".
fn custom_fields_group(dialog: &adw::PreferencesDialog, edit: &Edit, start: &Profile) -> adw::PreferencesGroup {
    use melatonin_core::profile::FieldIds;
    let g = adw::PreferencesGroup::builder()
        .title("Custom fields")
        .description(
            "Your own fields, with the tag id each file type stores them under (for example MOOD for Vorbis and TXXX:MOOD \
             for ID3). Add the field's name to “Fields shown” to edit it in the tag editor.",
        )
        .build();
    let shown: Rc<RefCell<Vec<gtk::Widget>>> = Rc::default();
    let fields = Rc::new(RefCell::new(start.fields.clone()));
    // Redraw the rows from `fields`.
    let render: Rc<RefCell<Option<Redraw>>> = Rc::default();
    let draw: Rc<dyn Fn()> = {
        let (g, shown, fields, edit, render) = (g.clone(), shown.clone(), fields.clone(), edit.clone(), render.clone());
        Rc::new(move || {
            for r in shown.borrow_mut().drain(..) {
                g.remove(&r);
            }
            let names: Vec<String> = fields.borrow().keys().cloned().collect();
            for name in names {
                let ids = fields.borrow().get(&name).cloned().unwrap_or_default();
                let row = adw::ExpanderRow::builder()
                    .title(gtk::glib::markup_escape_text(&name))
                    .build();
                let kinds: [(&str, &Option<String>, IdSetter); 4] = [
                    ("Vorbis, FLAC, Opus", &ids.vorbis, |f, v| f.vorbis = v),
                    ("MP3 (ID3v2)", &ids.id3v2, |f, v| f.id3v2 = v),
                    ("M4A", &ids.mp4, |f, v| f.mp4 = v),
                    ("APE, WavPack", &ids.ape, |f, v| f.ape = v),
                ];
                for (title, value, set) in kinds {
                    // Saved on Enter or the ✓ button, not on every key: a change to the fields reads the library
                    // again.
                    let entry = adw::EntryRow::builder()
                        .title(title)
                        .text(value.as_deref().unwrap_or(""))
                        .show_apply_button(true)
                        .build();
                    let (edit, fields, name) = (edit.clone(), fields.clone(), name.clone());
                    entry.connect_apply(move |e| {
                        let text = e.text().trim().to_owned();
                        let v = (!text.is_empty()).then_some(text);
                        let mut all = fields.borrow_mut();
                        if let Some(f) = all.get_mut(&name) {
                            set(f, v);
                        }
                        let snapshot = all.clone();
                        drop(all);
                        edit(&|p| p.fields = snapshot.clone());
                    });
                    row.add_row(&entry);
                }
                let remove = adw::ButtonRow::builder().title("Remove this field").build();
                remove.add_css_class("destructive-action");
                {
                    let (edit, fields, name, render) = (edit.clone(), fields.clone(), name.clone(), render.clone());
                    remove.connect_activated(move |_| {
                        fields.borrow_mut().remove(&name);
                        let snapshot = fields.borrow().clone();
                        edit(&|p| p.fields = snapshot.clone());
                        if let Some(r) = render.borrow().clone() {
                            r();
                        }
                    });
                }
                row.add_row(&remove);
                g.add(&row);
                shown.borrow_mut().push(row.upcast());
            }
            let add = adw::ButtonRow::builder()
                .title("Add a custom field…")
                .start_icon_name("list-add-symbolic")
                .build();
            {
                let (edit, fields, render) = (edit.clone(), fields.clone(), render.clone());
                add.connect_activated(move |b| {
                    let (edit, fields, render) = (edit.clone(), fields.clone(), render.clone());
                    dialogs::ask_text(b, "New custom field", "", "Add", move |name| {
                        let name = name.trim().to_lowercase().replace(' ', "_");
                        if name.is_empty() || fields.borrow().contains_key(&name) {
                            return;
                        }
                        // Start with the usual ids, which the person can change.
                        let upper = name.to_uppercase();
                        fields.borrow_mut().insert(
                            name,
                            FieldIds {
                                vorbis: Some(upper.clone()),
                                id3v2: Some(format!("TXXX:{upper}")),
                                mp4: Some(format!("----:com.apple.iTunes:{upper}")),
                                ape: Some(upper),
                            },
                        );
                        let snapshot = fields.borrow().clone();
                        edit(&|p| p.fields = snapshot.clone());
                        if let Some(r) = render.borrow().clone() {
                            r();
                        }
                    });
                });
            }
            g.add(&add);
            shown.borrow_mut().push(add.upcast());
        })
    };
    *render.borrow_mut() = Some(draw.clone());
    let _ = dialog;
    draw();
    g
}

/// Open the editor for profile `name` as a sub-page of the settings dialog. `refresh` is called after anything
/// that adds, renames or removes a profile, so the lists behind this page are redrawn.
pub fn open(dialog: &adw::PreferencesDialog, w: &Writer, name: &str, refresh: Rc<dyn Fn()>) {
    let start = base_profile(&w.state.borrow().config, name);
    open_with(dialog, w, name, start, refresh);
}

fn open_with(dialog: &adw::PreferencesDialog, w: &Writer, name: &str, start: Profile, refresh: Rc<dyn Fn()>) {
    let cur = Rc::new(RefCell::new(start.clone()));
    let edit: Edit = {
        let (cur, w, name) = (cur.clone(), w.clone(), name.to_owned());
        Rc::new(move |f| {
            let mut p = cur.borrow_mut();
            f(&mut p);
            w.set(&["profiles", &name], p.to_toml_item());
        })
    };
    let page = adw::PreferencesPage::new();

    // ---- Used by ----
    let users = w.state.borrow().config.profile_users(name);
    let g = adw::PreferencesGroup::builder()
        .title(gtk::glib::markup_escape_text(&format!("Profile “{name}”")))
        .description(
            "Changing a profile changes every library and folder that uses it. These settings are saved in your \
             config file under [profiles].",
        )
        .build();
    g.add(
        &adw::ActionRow::builder()
            .title("Used by")
            .subtitle(gtk::glib::markup_escape_text(&if users.is_empty() {
                "No library uses this profile.".to_owned()
            } else {
                users.join("\n")
            }))
            .build(),
    );
    page.add(&g);

    // ---- Reading tags ----
    let g = adw::PreferencesGroup::builder()
        .title("Reading tags")
        .description("Your files are never changed by these settings.")
        .build();
    // The warning further down follows this list, and its fix button adds to it: both need the other.
    let update_warning_slot: Rc<RefCell<Option<Redraw>>> = Rc::default();
    let set_separators = {
        let (edit, uw) = (edit.clone(), update_warning_slot.clone());
        let (row, set) = chiplist::row_with_setter(
            "Split one tag into several artists",
            "Some files put several names in one tag, like “aldn; glaive”. These characters split such a value into \
             separate names (artist, album artist, genre, composer). “&”, “/” and “,” are not on the list because \
             real names contain them. Changing this reads this profile's files again.",
            &start.split_separators,
            false,
            move |v| {
                edit(&|p| p.split_separators = v.clone());
                if let Some(u) = uw.borrow().as_ref() {
                    u();
                }
            },
        );
        g.add(&row);
        set
    };
    page.add(&g);

    // ---- Saving several values ----
    let g = adw::PreferencesGroup::builder()
        .title("Saving several artists")
        .description(
            "How the tag editor writes several artists (or genres) when you save, for each file type. Separate \
             entries are clearest, but some players read only the first entry of an MP3 or M4A.",
        )
        .build();
    let warning = adw::ActionRow::builder()
        .title("Joined values would not split again")
        .subtitle("The text between joined values is not in “Split one tag into several artists”.")
        .build();
    warning.add_css_class("warning");
    let fix = gtk::Button::with_label("Add it to the split list");
    fix.set_valign(gtk::Align::Center);
    warning.add_suffix(&fix);
    let update_warning: Rc<dyn Fn()> = {
        let (cur, warning) = (cur.clone(), warning.clone());
        Rc::new(move || {
            let p = cur.borrow();
            warning.set_visible(!p.multi_value.round_trips(&p.split_separators));
        })
    };
    *update_warning_slot.borrow_mut() = Some(update_warning.clone());
    update_warning();
    {
        let (edit, cur, uw) = (edit.clone(), cur.clone(), update_warning.clone());
        fix.connect_clicked(move |_| {
            let sep = cur.borrow().multi_value.joined_with.clone();
            edit(&|p| {
                if !p.split_separators.contains(&sep) {
                    p.split_separators.push(sep.clone());
                }
            });
            // Show it in the list above, so that list's next change keeps it.
            set_separators(cur.borrow().split_separators.clone());
            uw();
        });
    }
    let mv = &start.multi_value;
    macro_rules! style_row {
        ($title:expr, $sub:expr, $field:ident) => {{
            let (edit, uw) = (edit.clone(), update_warning.clone());
            g.add(&combo($title, $sub, &STYLES, style_index(mv.$field), move |i| {
                edit(&|p| p.multi_value.$field = style_at(i));
                uw();
            }));
        }};
    }
    style_row!("FLAC", "", flac);
    style_row!("Ogg Vorbis", "", ogg);
    style_row!("Opus", "", opus);
    style_row!("WavPack", "", wavpack);
    style_row!("MP3 (ID3v2.4)", "ID3v2.4 stores separate values in one tag.", mp3);
    style_row!(
        "M4A / MP4",
        "Many players show only the first of several values; the ARTISTS list keeps every name for those that read it.",
        mp4
    );
    {
        let (edit, uw) = (edit.clone(), update_warning.clone());
        g.add(&entry("Put between joined values", &mv.joined_with, move |t| {
            edit(&|p| p.multi_value.joined_with = t.clone());
            uw();
        }));
    }
    {
        let edit = edit.clone();
        g.add(&combo(
            "MP3 with ID3v2.3",
            "ID3v2.3 cannot store separate values. Upgrading saves the file as ID3v2.4, which very old players may not read.",
            &["Keep ID3v2.3 (joined)", "Upgrade to ID3v2.4 (separate)"],
            u32::from(mv.id3v23 == Id3v23Policy::Upgrade),
            move |i| {
                edit(&|p| {
                    p.multi_value.id3v23 = if i == 1 { Id3v23Policy::Upgrade } else { Id3v23Policy::Keep }
                })
            },
        ));
    }
    {
        let edit = edit.clone();
        g.add(&combo(
            "ID3v2.3 files that stay ID3v2.3",
            "",
            &["Joined into one entry", "Joined, plus an ARTISTS list"],
            u32::from(mv.mp3_v23_style == MultiValueStyle::JoinedWithList),
            move |i| {
                edit(&|p| {
                    p.multi_value.mp3_v23_style = if i == 1 {
                        MultiValueStyle::JoinedWithList
                    } else {
                        MultiValueStyle::Joined
                    }
                })
            },
        ));
    }
    g.add(&warning);
    page.add(&g);

    // ---- Numbering ----
    let n = &start.numbering;
    let g = adw::PreferencesGroup::builder()
        .title("Track and disc numbers")
        .description("Used when you reorder tracks in the tag editor.")
        .build();
    {
        let edit = edit.clone();
        g.add(&combo(
            "Store as",
            "",
            &["Separate track and disc fields", "One combined field"],
            u32::from(n.layout == NumberingLayout::Combined),
            move |i| {
                edit(&|p| {
                    p.numbering.layout = if i == 1 {
                        NumberingLayout::Combined
                    } else {
                        NumberingLayout::Separate
                    }
                })
            },
        ));
    }
    {
        let edit = edit.clone();
        g.add(&entry(
            "Combined format ({disc}, {track})",
            &n.combined_format,
            move |t| edit(&|p| p.numbering.combined_format = t.clone()),
        ));
    }
    {
        let edit = edit.clone();
        g.add(&spin("Track number digits", (1.0, 4.0), n.track_digits, move |v| {
            edit(&|p| p.numbering.track_digits = v)
        }));
    }
    {
        let edit = edit.clone();
        g.add(&spin("Disc number digits", (1.0, 3.0), n.disc_digits, move |v| {
            edit(&|p| p.numbering.disc_digits = v)
        }));
    }
    for (title, on, set) in [
        (
            "Include the track total",
            n.include_track_total,
            (|p: &mut Profile, v| p.numbering.include_track_total = v) as fn(&mut Profile, bool),
        ),
        ("Include the disc total", n.include_disc_total, |p, v| {
            p.numbering.include_disc_total = v
        }),
        ("Restart numbering on each disc", n.restart_each_disc, |p, v| {
            p.numbering.restart_each_disc = v
        }),
        ("Renumber automatically when reordering", n.automatic, |p, v| {
            p.numbering.automatic = v
        }),
    ] {
        let edit = edit.clone();
        g.add(&toggle(title, "", on, move |v| edit(&|p| set(p, v))));
    }
    page.add(&g);

    // ---- Albums ----
    let gr = &start.grouping;
    let g = adw::PreferencesGroup::builder()
        .title("Albums")
        .description("How tracks are grouped into albums and which ones are singles.")
        .build();
    {
        let edit = edit.clone();
        g.add(&chiplist::row(
            "Fields that identify an album",
            "Tracks with the same values for all of these form one album: album, albumartist and any field below.",
            &gr.signature,
            false,
            move |v| edit(&|p| p.grouping.signature = v.clone()),
        ));
    }
    {
        let edit = edit.clone();
        g.add(&combo(
            "Tracks without an album tag",
            "",
            &["Form an album from their folder", "Are singles"],
            u32::from(gr.untagged == UntaggedMode::Single),
            move |i| {
                edit(&|p| {
                    p.grouping.untagged = if i == 1 {
                        UntaggedMode::Single
                    } else {
                        UntaggedMode::Folder
                    }
                })
            },
        ));
    }
    {
        let edit = edit.clone();
        g.add(&toggle(
            "Mixed folders make singles",
            "Untagged tracks in a folder that holds several different albums become singles.",
            gr.conflicting_album_tags_make_singles,
            move |v| edit(&|p| p.grouping.conflicting_album_tags_make_singles = v),
        ));
    }
    {
        let edit = edit.clone();
        g.add(&chiplist::row(
            "Folders of singles",
            "Untagged tracks in a folder with one of these names are singles.",
            &gr.singles_folder_names,
            false,
            move |v| edit(&|p| p.grouping.singles_folder_names = v.clone()),
        ));
    }
    {
        let edit = edit.clone();
        g.add(&chiplist::row(
            "Release types of singles",
            "A group whose tracks all have one of these release types is a single.",
            &gr.single_release_types,
            false,
            move |v| edit(&|p| p.grouping.single_release_types = v.clone()),
        ));
    }
    page.add(&g);

    // ---- Artwork ----
    let a = &start.artwork;
    let g = adw::PreferencesGroup::builder()
        .title("Artwork")
        .description("Where covers come from. The first source that has one wins.")
        .build();
    type ListEdit = fn(&mut Profile, Vec<String>);
    let lists: [(&str, &str, &Vec<String>, bool, ListEdit); 5] = [
        (
            "Album cover sources",
            "external:<pattern>, embedded:front or embedded:any.",
            &a.album_sources,
            true,
            |p, v| p.artwork.album_sources = v,
        ),
        (
            "Track cover sources",
            "As above, and “album” for the album's cover.",
            &a.track_sources,
            true,
            |p, v| p.artwork.track_sources = v,
        ),
        (
            "Cover file names",
            "Image files next to the music that are shown and editable (for example cover.*).",
            &a.external_patterns,
            false,
            |p, v| p.artwork.external_patterns = v,
        ),
        ("Image file types", "", &a.external_extensions, false, |p, v| {
            p.artwork.external_extensions = v
        }),
        (
            "Sync rules",
            "For example “external:cover.* = embedded:front”. Offered, never applied silently.",
            &a.sync_rules,
            false,
            |p, v| p.artwork.sync_rules = v,
        ),
    ];
    for (title, sub, items, reorder, set) in lists {
        let edit = edit.clone();
        g.add(&chiplist::row(title, sub, items, reorder, move |v| {
            edit(&|p| set(p, v.clone()))
        }));
    }
    page.add(&g);

    // ---- Editor fields ----
    let g = adw::PreferencesGroup::builder()
        .title("Editor fields")
        .description("Which fields the tag editor shows, by name (title, artist, album, albumartist, date, …).")
        .build();
    let fields: [(&str, &str, &Vec<String>, ListEdit); 3] = [
        ("Fields shown", "In this order.", &start.editor_fields, |p, v| {
            p.editor_fields = v
        }),
        (
            "Fields of the album",
            "Edited once for all tracks of an album.",
            &start.album_fields,
            |p, v| p.album_fields = v,
        ),
        ("Fields of a disc", "", &start.disc_fields, |p, v| p.disc_fields = v),
    ];
    for (title, sub, items, set) in fields {
        let edit = edit.clone();
        g.add(&chiplist::row(title, sub, items, true, move |v| {
            edit(&|p| set(p, v.clone()))
        }));
    }
    page.add(&g);
    page.add(&custom_fields_group(dialog, &edit, &start));

    // ---- The profile itself ----
    let g = adw::PreferencesGroup::builder().title("This profile").build();
    let copy = adw::ButtonRow::builder()
        .title("Copy settings from another profile…")
        .start_icon_name("edit-copy-symbolic")
        .build();
    {
        let (dialog, w, name, cur, refresh) =
            (dialog.clone(), w.clone(), name.to_owned(), cur.clone(), refresh.clone());
        copy.connect_activated(move |_| {
            copy_dialog(&dialog, &w, &name, cur.borrow().clone(), refresh.clone());
        });
    }
    g.add(&copy);
    if name != DEFAULT_PROFILE {
        let rename = adw::ButtonRow::builder().title("Rename this profile…").build();
        {
            let (dialog, w, name, cur, refresh) =
                (dialog.clone(), w.clone(), name.to_owned(), cur.clone(), refresh.clone());
            rename.connect_activated(move |_| {
                let (dialog2, w, name, cur, refresh) =
                    (dialog.clone(), w.clone(), name.clone(), cur.clone(), refresh.clone());
                let initial = name.clone();
                dialogs::ask_text(&dialog, "Rename profile", &initial, "Rename", move |new| {
                    if let Some(why) = name_problem(&w.state.borrow().config, &new) {
                        (w.toast)(why);
                        return;
                    }
                    let new = new.trim().to_owned();
                    let libs = w.state.borrow().config.libraries_renaming_profile(&name, &new);
                    let had_libraries = !w.state.borrow().config.libraries.is_empty();
                    w.set(&["profiles", &new], cur.borrow().to_toml_item());
                    if had_libraries {
                        w.set(&["libraries"], libraries_item(&libs));
                    }
                    forget(&w, &name);
                    dialog2.pop_subpage();
                    refresh();
                });
            });
        }
        g.add(&rename);
        let delete = adw::ButtonRow::builder().title("Delete this profile").build();
        delete.add_css_class("destructive-action");
        {
            let (dialog, w, name, refresh) = (dialog.clone(), w.clone(), name.to_owned(), refresh.clone());
            delete.connect_activated(move |b| {
                let users = w.state.borrow().config.profile_users(&name);
                if !users.is_empty() {
                    (w.toast)(&format!("Still used by: {}", users.join(", ")));
                    return;
                }
                let (dialog, w, name, refresh) = (dialog.clone(), w.clone(), name.clone(), refresh.clone());
                dialogs::confirm(
                    b,
                    "Delete this profile?",
                    "Your music files are not affected.",
                    "Delete",
                    true,
                    move || {
                        forget(&w, &name);
                        dialog.pop_subpage();
                        refresh();
                    },
                );
            });
        }
        g.add(&delete);
    }
    page.add(&g);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    let nav = adw::NavigationPage::builder()
        .title(gtk::glib::markup_escape_text(&format!("Profile “{name}”")))
        .child(&toolbar)
        .build();
    // Back on the lists behind this page: they show what changed.
    {
        let refresh = refresh.clone();
        nav.connect_hidden(move |_| refresh());
    }
    dialog.push_subpage(&nav);
}

/// Copy chosen sections from another profile into `name`.
fn copy_dialog(dialog: &adw::PreferencesDialog, w: &Writer, name: &str, current: Profile, refresh: Rc<dyn Fn()>) {
    let cfg = w.state.borrow().config.clone();
    let sources: Vec<String> = profile_names(&cfg).into_iter().filter(|p| p != name).collect();
    if sources.is_empty() {
        (w.toast)("There is no other profile to copy from.");
        return;
    }
    let alert = adw::AlertDialog::new(
        Some("Copy settings"),
        Some(&format!(
            "Replace the chosen settings of “{name}” with those of another profile."
        )),
    );
    let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let from = gtk::DropDown::from_strings(&sources.iter().map(String::as_str).collect::<Vec<_>>());
    super::readable::dropdown(&from);
    body.append(&gtk::Label::builder().label("Copy from").xalign(0.0).build());
    body.append(&from);
    let checks: Vec<(Section, gtk::CheckButton)> = Section::ALL
        .iter()
        .map(|s| {
            let c = gtk::CheckButton::with_label(s.label());
            c.set_active(true);
            body.append(&c);
            (*s, c)
        })
        .collect();
    alert.set_extra_child(Some(&body));
    alert.add_responses(&[("cancel", "Cancel"), ("copy", "Copy")]);
    alert.set_response_appearance("copy", adw::ResponseAppearance::Suggested);
    alert.set_close_response("cancel");
    let (dialog2, w, name) = (dialog.clone(), w.clone(), name.to_owned());
    alert.connect_response(Some("copy"), move |_, _| {
        let Some(src_name) = sources.get(from.selected() as usize) else {
            return;
        };
        let chosen: Vec<Section> = checks.iter().filter(|(_, c)| c.is_active()).map(|(s, _)| *s).collect();
        if chosen.is_empty() {
            return;
        }
        let src = base_profile(&w.state.borrow().config, src_name);
        let out = copy_sections(&src, &current, &chosen);
        w.set(&["profiles", &name], out.to_toml_item());
        // Show the copied values: reopen the page on the new profile.
        dialog2.pop_subpage();
        refresh();
        open_with(&dialog2, &w, &name, out, refresh.clone());
    });
    alert.present(Some(dialog));
}

/// "New profile…": a name and a starting point (the built-in defaults or an existing profile).
pub fn new_profile_dialog(dialog: &adw::PreferencesDialog, w: &Writer, refresh: Rc<dyn Fn()>) {
    let cfg = w.state.borrow().config.clone();
    let names = profile_names(&cfg);
    let alert = adw::AlertDialog::new(
        Some("New profile"),
        Some("Name the profile and choose what it starts from."),
    );
    let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let name_entry = gtk::Entry::new();
    name_entry.set_placeholder_text(Some("Name"));
    name_entry.set_activates_default(true);
    let mut choices = vec!["Built-in defaults".to_owned()];
    choices.extend(names.iter().map(|n| format!("A copy of “{n}”")));
    let from = gtk::DropDown::from_strings(&choices.iter().map(String::as_str).collect::<Vec<_>>());
    super::readable::dropdown(&from);
    body.append(&name_entry);
    body.append(&gtk::Label::builder().label("Start from").xalign(0.0).build());
    body.append(&from);
    alert.set_extra_child(Some(&body));
    alert.add_responses(&[("cancel", "Cancel"), ("create", "Create")]);
    alert.set_response_appearance("create", adw::ResponseAppearance::Suggested);
    alert.set_default_response(Some("create"));
    alert.set_close_response("cancel");
    let (dialog2, w) = (dialog.clone(), w.clone());
    let typed = name_entry.clone();
    alert.connect_response(Some("create"), move |_, _| {
        let name = typed.text().trim().to_owned();
        if let Some(why) = name_problem(&w.state.borrow().config, &name) {
            (w.toast)(why);
            return;
        }
        let start = match from.selected() {
            0 => Profile::default(),
            i => names
                .get(i as usize - 1)
                .map_or_else(Profile::default, |n| base_profile(&w.state.borrow().config, n)),
        };
        w.set(&["profiles", &name], start.to_toml_item());
        refresh();
        open_with(&dialog2, &w, &name, start, refresh.clone());
    });
    alert.present(Some(dialog));
    name_entry.grab_focus();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(text: &str) -> Config {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn names_are_checked_before_a_profile_is_created() {
        let c = cfg("[profiles.jazz]\n[[libraries]]\nname='x'\nroots=['/m']\nprofile='pop'\n");
        assert!(name_problem(&c, "").is_some());
        assert!(
            name_problem(&c, "a/b").is_some(),
            "characters that need quoting in the file"
        );
        assert!(name_problem(&c, "Jazz").is_some(), "names compare without case");
        assert!(name_problem(&c, "default").is_some());
        assert!(name_problem(&c, "pop").is_some(), "a name a library already uses");
        assert!(name_problem(&c, "Live recordings").is_none());
    }

    #[test]
    fn the_default_profile_comes_first_and_every_used_name_is_listed() {
        let c = cfg("[profiles.jazz]\n[[libraries]]\nname='x'\nroots=['/m']\nprofile='pop'\n");
        assert_eq!(profile_names(&c), ["default", "jazz", "pop"]);
    }

    #[test]
    fn an_undefined_profile_starts_as_a_copy_of_the_default() {
        let c = cfg("[profiles.default]\nsplit_separators = [' / ']\n");
        assert_eq!(base_profile(&c, "new").split_separators, [" / "]);
        assert_eq!(base_profile(&c, "default").split_separators, [" / "]);
    }

    #[test]
    fn style_choices_map_both_ways() {
        for s in [
            MultiValueStyle::Separate,
            MultiValueStyle::Joined,
            MultiValueStyle::JoinedWithList,
        ] {
            assert_eq!(style_at(style_index(s)), s);
        }
    }
}
