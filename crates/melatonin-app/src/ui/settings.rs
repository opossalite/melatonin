//! Settings window (plan 8.2). Every change is written to `overrides/config.toml` (never to
//! `~/.config/melatonin`) and then reloaded, so the app and the services pick it up at once.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use melatonin_core::cache;
use melatonin_core::config::{self, Config, LibraryDef, ReplayGainMode};
use melatonin_core::fs_safety::AppFs;
use melatonin_core::paths::AppPaths;
use melatonin_core::theme;
use melatonin_service::LibraryCommand;

use super::ctx::Ctx;
use super::profiles;
use super::reload::Reloader;
use super::{Shared, dialogs, theme_dirs};

type Callback = Rc<dyn Fn()>;
type Toast = Rc<dyn Fn(&str)>;

/// `roots` plus `new`, without duplicates and keeping the order.
pub fn roots_with(roots: &[PathBuf], new: &Path) -> Vec<PathBuf> {
    let mut out = roots.to_vec();
    if !out.iter().any(|r| r == new) {
        out.push(new.to_path_buf());
    }
    out
}

/// A file-name-safe version of a theme name ("My Theme!" → "my-theme").
pub fn theme_slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "theme".into() } else { out }
}

/// `slug`, or `slug-2`, `slug-3`… when that name is taken: duplicating never overwrites a theme
/// the user may have edited.
pub fn unique_slug(slug: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(slug) {
        return slug.to_string();
    }
    (2..)
        .map(|n| format!("{slug}-{n}"))
        .find(|s| !taken(s))
        .expect("unbounded")
}

/// Provider names from a comma separated entry.
pub fn parse_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// The `libraries` setting as TOML: an array of tables, one per library.
pub fn libraries_item(libs: &[LibraryDef]) -> toml_edit::Item {
    let strings = |v: &[PathBuf]| {
        let mut a = toml_edit::Array::new();
        for p in v {
            a.push(p.to_string_lossy().as_ref());
        }
        a
    };
    let mut tables = toml_edit::ArrayOfTables::new();
    for l in libs {
        let mut t = toml_edit::Table::new();
        t["name"] = toml_edit::value(l.name.as_str());
        t["roots"] = toml_edit::value(strings(&l.roots));
        t["profile"] = toml_edit::value(l.profile.as_str());
        t["playlist_dirs"] = toml_edit::value(strings(&l.playlist_dirs));
        t["lyrics_dirs"] = toml_edit::value(strings(&l.lyrics_dirs));
        let mut fp = toml_edit::InlineTable::new();
        for (dir, name) in &l.folder_profiles {
            fp.insert(dir.to_string_lossy().as_ref(), name.as_str().into());
        }
        t["folder_profiles"] = toml_edit::value(fp);
        tables.push(t);
    }
    toml_edit::Item::ArrayOfTables(tables)
}

fn array(items: &[String]) -> toml_edit::Item {
    let mut a = toml_edit::Array::new();
    for i in items {
        a.push(i.as_str());
    }
    toml_edit::value(a)
}

#[derive(Clone)]
pub(super) struct Writer {
    pub(super) state: Shared,
    reloader: Rc<Reloader>,
    pub(super) toast: Rc<dyn Fn(&str)>,
}

impl Writer {
    pub(super) fn set(&self, key: &[&str], value: toml_edit::Item) {
        let paths = self.state.borrow().paths.clone();
        match config::write_override(&AppFs::new(&paths), &paths, key, value) {
            Ok(()) => self.reloader.reload(),
            Err(e) => (self.toast)(&format!("Could not save the setting: {e}")),
        }
    }

    /// Take a key out of the override file (the setting goes back to config.toml or the default).
    pub(super) fn remove(&self, key: &[&str]) {
        let paths = self.state.borrow().paths.clone();
        match config::remove_override(&AppFs::new(&paths), &paths, key) {
            Ok(()) => self.reloader.reload(),
            Err(e) => (self.toast)(&format!("Could not save the setting: {e}")),
        }
    }
}

fn switch(
    group: &adw::PreferencesGroup,
    w: &Writer,
    title: &str,
    subtitle: &str,
    on: bool,
    key: &'static [&'static str],
) {
    let row = adw::SwitchRow::builder()
        .title(title)
        .subtitle(subtitle)
        .active(on)
        .build();
    let w = w.clone();
    row.connect_active_notify(move |r| w.set(key, toml_edit::value(r.is_active())));
    group.add(&row);
}

fn spin(
    group: &adw::PreferencesGroup,
    w: &Writer,
    title: &str,
    range: (f64, f64, f64),
    value: f64,
    key: &'static [&'static str],
    as_int: bool,
) {
    let row = adw::SpinRow::with_range(range.0, range.1, range.2);
    row.set_title(title);
    row.set_value(value);
    if !as_int {
        row.set_digits(1);
    }
    let w = w.clone();
    row.connect_value_notify(move |r| {
        w.set(
            key,
            if as_int {
                toml_edit::value(r.value() as i64)
            } else {
                toml_edit::value(r.value())
            },
        )
    });
    group.add(&row);
}

/// The "Artists" group: how a tag with several names is read (a profile setting), and how several artists are shown.
fn render_artists(
    group: &adw::PreferencesGroup,
    shown: &Rc<std::cell::RefCell<Vec<gtk::Widget>>>,
    w: &Writer,
    state: &Shared,
    dialog: &adw::PreferencesDialog,
    refresh: Rc<dyn Fn()>,
) {
    for r in shown.borrow_mut().drain(..) {
        group.remove(&r);
    }
    let cfg = state.borrow().config.clone();
    let libs = cfg.libraries_resolved();
    // One library and no folder with its own profile: its settings are right here.
    let single = (libs.len() == 1 && libs[0].folder_profiles.is_empty()).then(|| libs[0].profile.clone());
    if let Some(name) = &single {
        let chips = profiles::split_row(w, name);
        group.add(&chips);
        shown.borrow_mut().push(chips.upcast());
        let saving = adw::ActionRow::builder()
            .title("Saving several artists…")
            .subtitle("Whether the tag editor writes separate entries or one joined entry, for each file type.")
            .activatable(true)
            .build();
        saving.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        {
            let (dialog, w, name, refresh) = (dialog.clone(), w.clone(), name.clone(), refresh.clone());
            saving.connect_activated(move |_| profiles::open(&dialog, &w, &name, refresh.clone()));
        }
        group.add(&saving);
        shown.borrow_mut().push(saving.upcast());
    } else {
        let note = adw::ActionRow::builder()
            .title("Per profile")
            .subtitle("Reading and saving several artists are set in each profile. Edit a profile below.")
            .build();
        group.add(&note);
        shown.borrow_mut().push(note.upcast());
    }
    let sep = adw::EntryRow::builder()
        .title("Show between several artists")
        .text(&cfg.interface.artist_separator)
        .show_apply_button(true)
        .build();
    let example = adw::ActionRow::builder().title("Example").build();
    let show_example = {
        let example = example.clone();
        move |separator: &str| {
            example.set_subtitle(&gtk::glib::markup_escape_text(&format!("aldn{separator}glaive")));
        }
    };
    show_example(&cfg.interface.artist_separator);
    {
        let show = show_example.clone();
        sep.connect_changed(move |e| show(e.text().as_str()));
    }
    {
        let w = w.clone();
        sep.connect_apply(move |e| w.set(&["interface", "artist_separator"], toml_edit::value(e.text().as_str())));
    }
    group.add(&sep);
    group.add(&example);
    shown.borrow_mut().push(sep.upcast());
    shown.borrow_mut().push(example.upcast());
}

/// The "Profiles" group: every profile with what uses it, and "New profile…".
fn render_profiles(
    group: &adw::PreferencesGroup,
    shown: &Rc<std::cell::RefCell<Vec<gtk::Widget>>>,
    w: &Writer,
    state: &Shared,
    dialog: &adw::PreferencesDialog,
    refresh: Rc<dyn Fn()>,
) {
    for r in shown.borrow_mut().drain(..) {
        group.remove(&r);
    }
    let cfg = state.borrow().config.clone();
    for name in profiles::profile_names(&cfg) {
        let users = cfg.profile_users(&name);
        let row = adw::ActionRow::builder()
            .title(gtk::glib::markup_escape_text(&name))
            .subtitle(gtk::glib::markup_escape_text(&if users.is_empty() {
                "Not used by a library".to_owned()
            } else {
                users.join(", ")
            }))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        {
            let (dialog, w, name, refresh) = (dialog.clone(), w.clone(), name.clone(), refresh.clone());
            row.connect_activated(move |_| profiles::open(&dialog, &w, &name, refresh.clone()));
        }
        group.add(&row);
        shown.borrow_mut().push(row.upcast());
    }
    let new = adw::ButtonRow::builder()
        .title("New profile…")
        .start_icon_name("list-add-symbolic")
        .build();
    {
        let (dialog, w, refresh) = (dialog.clone(), w.clone(), refresh.clone());
        new.connect_activated(move |_| profiles::new_profile_dialog(&dialog, &w, refresh.clone()));
    }
    group.add(&new);
    shown.borrow_mut().push(new.upcast());
}

/// Libraries: named sets of music folders, each with a metadata profile (docs/TAGGING_PLAN.md T4.5).
fn libraries_page(w: &Writer, state: &Shared, dialog: &adw::PreferencesDialog) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Libraries")
        .icon_name("library-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("Libraries")
        .description(
            "A library is a set of music folders that share a metadata profile. With none listed, the folders on the \
             Library page form one library. Profiles are written in the configuration file; see the documented \
             default_config.toml.",
        )
        .build();
    let artists = adw::PreferencesGroup::builder()
        .title("Artists")
        .description(
            "Two different settings: one decides how a tag that holds several names is read, the other only how \
             several artists are shown.",
        )
        .build();
    let profiles_group = adw::PreferencesGroup::builder()
        .title("Profiles")
        .description(
            "A profile holds the tagging settings of the libraries that use it: reading and saving several artists, \
             numbering, albums, artwork and the editor's fields. They are saved in your config file under [profiles].",
        )
        .build();
    page.add(&artists);
    page.add(&group);
    page.add(&profiles_group);
    let shown: Rc<std::cell::RefCell<Vec<adw::ExpanderRow>>> = Rc::default();
    let shown_artists: Rc<std::cell::RefCell<Vec<gtk::Widget>>> = Rc::default();
    let shown_profiles: Rc<std::cell::RefCell<Vec<gtk::Widget>>> = Rc::default();
    let again: Rc<std::cell::RefCell<Option<Callback>>> = Rc::default();
    let render: Rc<dyn Fn()> = {
        let (group, shown, state, w, again) = (group.clone(), shown.clone(), state.clone(), w.clone(), again.clone());
        let (artists, shown_artists, profiles_group, shown_profiles, dialog) = (
            artists.clone(),
            shown_artists.clone(),
            profiles_group.clone(),
            shown_profiles.clone(),
            dialog.clone(),
        );
        Rc::new(move || {
            for r in shown.borrow_mut().drain(..) {
                group.remove(&r);
            }
            // What a profile page does to the lists behind it: draw them again.
            let refresh: Rc<dyn Fn()> = {
                let again = again.clone();
                Rc::new(move || {
                    let r = again.borrow().clone();
                    if let Some(r) = r {
                        r();
                    }
                })
            };
            render_artists(&artists, &shown_artists, &w, &state, &dialog, refresh.clone());
            render_profiles(&profiles_group, &shown_profiles, &w, &state, &dialog, refresh.clone());
            let (libs, profiles) = {
                let s = state.borrow();
                let mut names = vec![config::DEFAULT_PROFILE.to_owned()];
                names.extend(
                    s.config
                        .profiles
                        .keys()
                        .filter(|k| *k != config::DEFAULT_PROFILE)
                        .cloned(),
                );
                (s.config.libraries_resolved(), names)
            };
            let explicit = !state.borrow().config.libraries.is_empty();
            for (i, lib) in libs.iter().enumerate() {
                let row = adw::ExpanderRow::builder()
                    .title(gtk::glib::markup_escape_text(&lib.name))
                    .subtitle(gtk::glib::markup_escape_text(&format!(
                        "{} folder(s) · profile {}",
                        lib.roots.len(),
                        lib.profile
                    )))
                    .build();
                let combo = adw::ComboRow::builder()
                    .title("Profile")
                    .model(&gtk::StringList::new(
                        &profiles.iter().map(String::as_str).collect::<Vec<_>>(),
                    ))
                    .selected(profiles.iter().position(|p| *p == lib.profile).unwrap_or(0) as u32)
                    .build();
                super::readable::combo_row(&combo);
                {
                    let (w, state, profiles) = (w.clone(), state.clone(), profiles.clone());
                    combo.connect_selected_notify(move |c| {
                        let mut libs = state.borrow().config.libraries_resolved();
                        let Some(name) = profiles.get(c.selected() as usize) else {
                            return;
                        };
                        if libs.get(i).is_some_and(|l| l.profile != *name) {
                            libs[i].profile = name.clone();
                            w.set(&["libraries"], libraries_item(&libs));
                        }
                    });
                }
                row.add_row(&combo);
                let edit_profile = adw::ActionRow::builder()
                    .title(gtk::glib::markup_escape_text(&format!(
                        "Edit profile “{}”",
                        lib.profile
                    )))
                    .activatable(true)
                    .build();
                edit_profile.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                {
                    let (dialog, w, name, refresh) = (dialog.clone(), w.clone(), lib.profile.clone(), refresh.clone());
                    edit_profile.connect_activated(move |_| profiles::open(&dialog, &w, &name, refresh.clone()));
                }
                row.add_row(&edit_profile);
                for root in &lib.roots {
                    row.add_row(
                        &adw::ActionRow::builder()
                            .title(gtk::glib::markup_escape_text(&root.to_string_lossy()))
                            .build(),
                    );
                }
                let add_folder = adw::ButtonRow::builder()
                    .title("Add a folder to this library…")
                    .start_icon_name("list-add-symbolic")
                    .build();
                {
                    let (w, state, again) = (w.clone(), state.clone(), again.clone());
                    add_folder.connect_activated(move |b| {
                        let chooser = gtk::FileDialog::builder().title("Add a music folder").build();
                        let (w, state, again) = (w.clone(), state.clone(), again.clone());
                        chooser.select_folder(
                            b.root().and_downcast::<gtk::Window>().as_ref(),
                            gtk::gio::Cancellable::NONE,
                            move |res| {
                                if let Ok(file) = res
                                    && let Some(path) = file.path()
                                {
                                    let mut libs = state.borrow().config.libraries_resolved();
                                    if let Some(l) = libs.get_mut(i) {
                                        l.roots = roots_with(&l.roots, &path);
                                    }
                                    w.set(&["libraries"], libraries_item(&libs));
                                    if let Some(r) = again.borrow().as_ref() {
                                        r();
                                    }
                                }
                            },
                        );
                    });
                }
                row.add_row(&add_folder);
                if explicit {
                    let remove = adw::ButtonRow::builder().title("Remove this library").build();
                    remove.add_css_class("destructive-action");
                    let (w, state, again) = (w.clone(), state.clone(), again.clone());
                    remove.connect_activated(move |b| {
                        let (w, state, again) = (w.clone(), state.clone(), again.clone());
                        dialogs::confirm(
                            b,
                            "Remove this library?",
                            "Its tracks leave Melatonin. The files stay where they are.",
                            "Remove",
                            true,
                            move || {
                                let mut libs = state.borrow().config.libraries.clone();
                                if i < libs.len() {
                                    libs.remove(i);
                                }
                                w.set(&["libraries"], libraries_item(&libs));
                                if let Some(r) = again.borrow().as_ref() {
                                    r();
                                }
                            },
                        );
                    });
                    row.add_row(&remove);
                }
                group.add(&row);
                shown.borrow_mut().push(row);
            }
            let unknown = state.borrow().config.unknown_profiles();
            if !unknown.is_empty() {
                group.set_description(Some(&format!(
                    "These profiles are not defined, so the default profile is used instead: {}.",
                    unknown.join(", ")
                )));
            }
        })
    };
    *again.borrow_mut() = Some(render.clone());
    render();
    let add = adw::ButtonRow::builder()
        .title("Add a library…")
        .start_icon_name("list-add-symbolic")
        .build();
    {
        let (w, state, again, dialog) = (w.clone(), state.clone(), again.clone(), dialog.clone());
        add.connect_activated(move |_| {
            let (w, state, again, dialog2) = (w.clone(), state.clone(), again.clone(), dialog.clone());
            dialogs::ask_text(&dialog, "New library", "", "Choose folder…", move |name| {
                let chooser = gtk::FileDialog::builder()
                    .title("Choose the library's music folder")
                    .build();
                let (w, state, again) = (w.clone(), state.clone(), again.clone());
                chooser.select_folder(
                    dialog2.root().and_downcast::<gtk::Window>().as_ref(),
                    gtk::gio::Cancellable::NONE,
                    move |res| {
                        if let Ok(file) = res
                            && let Some(path) = file.path()
                        {
                            let mut libs = state.borrow().config.libraries_resolved();
                            libs.push(LibraryDef {
                                name: name.clone(),
                                roots: vec![path],
                                ..Default::default()
                            });
                            w.set(&["libraries"], libraries_item(&libs));
                            if let Some(r) = again.borrow().as_ref() {
                                r();
                            }
                        }
                    },
                );
            });
        });
    }
    group.add(&add);
    page
}

fn add_music_folder(w: &Writer, state: &Shared, window: Option<&gtk::Window>, after: Rc<dyn Fn()>) {
    let chooser = gtk::FileDialog::builder().title("Add a music folder").build();
    let (w, state) = (w.clone(), state.clone());
    chooser.select_folder(window, gtk::gio::Cancellable::NONE, move |res| {
        if let Ok(file) = res
            && let Some(path) = file.path()
        {
            let roots = roots_with(&state.borrow().config.library.roots, &path);
            let list: Vec<String> = roots.iter().map(|r| r.to_string_lossy().into_owned()).collect();
            w.set(&["library", "roots"], array(&list));
            after();
        }
    });
}

/// Ctrl+O: pick a folder and add it to the library.
pub fn add_folder_dialog(state: Shared, reloader: Rc<Reloader>, toast: Rc<dyn Fn(&str)>, window: &gtk::Window) {
    let w = Writer {
        state: state.clone(),
        reloader,
        toast,
    };
    add_music_folder(&w, &state, Some(window), Rc::new(|| {}));
}

pub fn show(ctx: &Ctx, state: Shared, reloader: Rc<Reloader>, toast: Rc<dyn Fn(&str)>, anchor: &impl IsA<gtk::Widget>) {
    let w = Writer {
        state: state.clone(),
        reloader,
        toast,
    };
    let cfg: Config = state.borrow().config.clone();
    let dialog = adw::PreferencesDialog::new();
    dialog.set_title("Settings");

    // ---- Library ----
    let page = adw::PreferencesPage::builder()
        .title("Library")
        .icon_name("folder-music-symbolic")
        .build();
    let roots_group = adw::PreferencesGroup::builder()
        .title("Music folders")
        .description("Melatonin only reads these folders. It never changes your files.")
        .build();
    page.add(&roots_group);
    let shown_rows: Rc<std::cell::RefCell<Vec<adw::ActionRow>>> = Rc::default();
    // The remove buttons re-render the list, so the list needs a way to reach itself.
    let again: Rc<std::cell::RefCell<Option<Callback>>> = Rc::default();
    let render_roots: Rc<dyn Fn()> = {
        let again = again.clone();
        let (group, rows, state, w, anchor) = (
            roots_group.clone(),
            shown_rows.clone(),
            state.clone(),
            w.clone(),
            dialog.clone(),
        );
        Rc::new(move || {
            for r in rows.borrow_mut().drain(..) {
                group.remove(&r);
            }
            let roots = state.borrow().config.library.roots.clone();
            for root in roots {
                let row = adw::ActionRow::builder()
                    .title(gtk::glib::markup_escape_text(&root.to_string_lossy()))
                    .build();
                let remove = gtk::Button::builder()
                    .icon_name("list-remove-symbolic")
                    .valign(gtk::Align::Center)
                    .tooltip_text("Remove this folder")
                    .css_classes(["flat"])
                    .build();
                remove.update_property(&[gtk::accessible::Property::Label("Remove this folder")]);
                let (w, state, root2, anchor, again) =
                    (w.clone(), state.clone(), root.clone(), anchor.clone(), again.clone());
                remove.connect_clicked(move |_| {
                    let (w, state, root2, again) = (w.clone(), state.clone(), root2.clone(), again.clone());
                    dialogs::confirm(
                        &anchor,
                        "Remove this folder?",
                        "Its tracks leave the library. The files stay where they are.",
                        "Remove",
                        true,
                        move || {
                            let left: Vec<String> = state
                                .borrow()
                                .config
                                .library
                                .roots
                                .iter()
                                .filter(|r| **r != root2)
                                .map(|r| r.to_string_lossy().into_owned())
                                .collect();
                            w.set(&["library", "roots"], array(&left));
                            if let Some(render) = again.borrow().as_ref() {
                                render();
                            }
                        },
                    );
                });
                row.add_suffix(&remove);
                group.add(&row);
                rows.borrow_mut().push(row);
            }
        })
    };
    *again.borrow_mut() = Some(render_roots.clone());
    render_roots();
    {
        let add = adw::ButtonRow::builder()
            .title("Add folder…")
            .start_icon_name("list-add-symbolic")
            .build();
        let (w, state, dlg, render) = (w.clone(), state.clone(), dialog.clone(), render_roots.clone());
        add.connect_activated(move |_| {
            add_music_folder(
                &w,
                &state,
                dlg.root().and_downcast::<gtk::Window>().as_ref(),
                render.clone(),
            );
        });
        roots_group.add(&add);
    }
    {
        let g = adw::PreferencesGroup::new();
        switch(
            &g,
            &w,
            "Show hidden folders",
            "Also scan folders and files whose name starts with a dot.",
            cfg.library.show_hidden,
            &["library", "show_hidden"],
        );
        for (title, key, current) in [
            (
                "Skip folders named (comma separated)",
                &["library", "exclude_names"] as &'static [&'static str],
                cfg.library.exclude_names.join(", "),
            ),
            (
                "Skip these folders (full paths, comma separated)",
                &["library", "exclude_paths"],
                cfg.library
                    .exclude_paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        ] {
            let row = adw::EntryRow::builder()
                .title(title)
                .text(current)
                .show_apply_button(true)
                .build();
            let w = w.clone();
            row.connect_apply(move |e| w.set(key, array(&parse_list(e.text().as_str()))));
            g.add(&row);
        }
        let rescan = adw::ButtonRow::builder()
            .title("Rescan library now")
            .start_icon_name("view-refresh-symbolic")
            .build();
        let handle = ctx.handle.clone();
        rescan.connect_activated(move |_| handle.library(LibraryCommand::RescanAll));
        g.add(&rescan);
        page.add(&g);
    }
    dialog.add(&page);

    // ---- Libraries ----
    dialog.add(&libraries_page(&w, &state, &dialog));

    // ---- Playback ----
    let page = adw::PreferencesPage::builder()
        .title("Playback")
        .icon_name("media-playback-start-symbolic")
        .build();
    let g = adw::PreferencesGroup::builder().title("Volume").build();
    let rg = adw::ComboRow::builder()
        .title("Volume leveling (ReplayGain)")
        .subtitle("Plays quiet and loud songs at a similar volume.")
        .model(&gtk::StringList::new(&["Off", "Per track", "Per album"]))
        .selected(match cfg.playback.replaygain {
            ReplayGainMode::Off => 0,
            ReplayGainMode::Track => 1,
            ReplayGainMode::Album => 2,
        })
        .build();
    super::readable::combo_row(&rg);
    {
        let w = w.clone();
        rg.connect_selected_notify(move |r| {
            let v = ["off", "track", "album"][r.selected().min(2) as usize];
            w.set(&["playback", "replaygain"], toml_edit::value(v));
        });
    }
    g.add(&rg);
    spin(
        &g,
        &w,
        "Pre-amp (dB)",
        (-15.0, 15.0, 0.5),
        cfg.playback.replaygain_preamp_db,
        &["playback", "replaygain_preamp_db"],
        false,
    );
    switch(
        &g,
        &w,
        "Prevent clipping",
        "Lower the volume when leveling would distort.",
        cfg.playback.clipping_prevention,
        &["playback", "clipping_prevention"],
    );
    page.add(&g);
    let g = adw::PreferencesGroup::builder().title("Output").build();
    switch(
        &g,
        &w,
        "Bit-perfect output",
        "Sends the music unchanged. Turns off volume leveling and the volume slider.",
        cfg.playback.bit_perfect,
        &["playback", "bit_perfect"],
    );
    switch(
        &g,
        &w,
        "Exclusive mode",
        "Takes the sound device for Melatonin alone. Other apps will be silent while it plays.",
        cfg.playback.exclusive,
        &["playback", "exclusive"],
    );
    switch(
        &g,
        &w,
        "Resume on launch",
        "Pick up the queue and position where you left off.",
        cfg.playback.resume_on_launch,
        &["playback", "resume_on_launch"],
    );
    page.add(&g);
    dialog.add(&page);

    // ---- Interface ----
    let page = adw::PreferencesPage::builder()
        .title("Interface")
        .icon_name("preferences-desktop-appearance-symbolic")
        .build();
    let g = adw::PreferencesGroup::builder().title("Theme").build();
    let dirs = theme_dirs(&state.borrow().paths);
    let themes = theme::list_themes(&dirs);
    let names: Vec<String> = themes.iter().map(|t| t.display_name.clone()).collect();
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let combo = adw::ComboRow::builder()
        .title("Theme")
        .model(&gtk::StringList::new(&name_refs))
        .selected(themes.iter().position(|t| t.name == cfg.interface.theme).unwrap_or(0) as u32)
        .build();
    super::readable::combo_row(&combo);
    {
        let (w, themes) = (w.clone(), themes.clone());
        combo.connect_selected_notify(move |r| {
            if let Some(t) = themes.get(r.selected() as usize) {
                w.set(&["interface", "theme"], toml_edit::value(t.name.as_str()));
            }
        });
    }
    g.add(&combo);
    {
        let dup = adw::ButtonRow::builder()
            .title("Duplicate this theme to edit it…")
            .start_icon_name("edit-copy-symbolic")
            .build();
        let (w, state, dlg) = (w.clone(), state.clone(), dialog.clone());
        dup.connect_activated(move |_| {
            let (w, state) = (w.clone(), state.clone());
            dialogs::ask_text(&dlg, "Name for the copy", "My theme", "Duplicate", move |name| {
                let paths = state.borrow().paths.clone();
                let dirs = theme_dirs(&paths);
                let current = state.borrow().config.interface.theme.clone();
                let result = theme::load_theme(&dirs, &current)
                    .map_err(|e| e.to_string())
                    .and_then(|t| {
                        // A name already used (by a duplicate or any theme) gets a suffix.
                        let existing = theme::list_themes(&dirs);
                        let dup_dir = paths.duplicated_themes_dir();
                        let slug = unique_slug(&theme_slug(&name), |s| {
                            existing.iter().any(|t| t.name == s) || dup_dir.join(format!("{s}.toml")).exists()
                        });
                        let fs = AppFs::new(&paths);
                        fs.create_dir_all(&paths.duplicated_themes_dir())
                            .map_err(|e| e.to_string())?;
                        let file = paths.duplicated_themes_dir().join(format!("{slug}.toml"));
                        fs.write_atomic(&file, theme::duplicate_theme_toml(&t, &name).as_bytes())
                            .map_err(|e| e.to_string())?;
                        Ok(slug)
                    });
                match result {
                    Ok(slug) => w.set(&["interface", "theme"], toml_edit::value(slug)),
                    Err(e) => (w.toast)(&format!("Could not duplicate the theme: {e}")),
                }
            });
        });
        g.add(&dup);
    }
    page.add(&g);
    let g = adw::PreferencesGroup::builder().title("Window").build();
    switch(
        &g,
        &w,
        "Show the spectrum",
        "The musical spectrum above the playback bar.",
        cfg.interface.show_spectrum,
        &["interface", "show_spectrum"],
    );
    for (title, subtitle, on, key) in [
        (
            "Show the cover in the side panel",
            "The now-playing panel on the right.",
            cfg.interface.now_playing_show_cover,
            &["interface", "now_playing_show_cover"],
        ),
        (
            "Show title and artists in the side panel",
            "",
            cfg.interface.now_playing_show_title,
            &["interface", "now_playing_show_title"],
        ),
        (
            "Show technical details in the side panel",
            "Format, sample rate, bit depth, bitrate, length and ReplayGain.",
            cfg.interface.now_playing_show_tech,
            &["interface", "now_playing_show_tech"],
        ),
    ] {
        switch(&g, &w, title, subtitle, on, key);
    }
    spin(
        &g,
        &w,
        "Spectrum height",
        (40.0, 400.0, 10.0),
        f64::from(cfg.spectrum.height),
        &["spectrum", "height"],
        true,
    );
    switch(
        &g,
        &w,
        "Open albums and playlists with one click",
        "Otherwise one click selects and a second click opens.",
        cfg.interface.single_click_opens,
        &["interface", "single_click_opens"],
    );
    switch(
        &g,
        &w,
        "Notify on track change",
        "",
        cfg.interface.notifications,
        &["interface", "notifications"],
    );
    page.add(&g);
    dialog.add(&page);

    // ---- Lyrics ----
    let page = adw::PreferencesPage::builder()
        .title("Lyrics")
        .icon_name("format-text-bold-symbolic")
        .build();
    let g = adw::PreferencesGroup::new();
    switch(&g, &w, "Show lyrics", "", cfg.lyrics.enabled, &["lyrics", "enabled"]);
    switch(
        &g,
        &w,
        "Look for lyrics online",
        "Sends the artist and title of the playing song to the lyrics services.",
        cfg.lyrics.online,
        &["lyrics", "online"],
    );
    let prov = adw::EntryRow::builder()
        .title("Online services, in order (comma separated)")
        .text(cfg.lyrics.providers.join(", "))
        .build();
    {
        let w = w.clone();
        prov.connect_apply(move |e| w.set(&["lyrics", "providers"], array(&parse_list(e.text().as_str()))));
        prov.set_show_apply_button(true);
    }
    g.add(&prov);
    page.add(&g);
    dialog.add(&page);

    // ---- Advanced ----
    let page = adw::PreferencesPage::builder()
        .title("Advanced")
        .icon_name("applications-engineering-symbolic")
        .build();
    {
        let paths = state.borrow().paths.clone();
        if let Some(g) = problems_group(&paths) {
            page.add(&g);
        }
        page.add(&caches_group(&paths, &w.toast, anchor));
    }
    let g = adw::PreferencesGroup::builder()
        .title("Settings files")
        .description(
            "Melatonin never edits config.toml. Changes made here go to a separate overrides file that wins over it.",
        )
        .build();
    let paths = state.borrow().paths.clone();
    let open = adw::ButtonRow::builder()
        .title("Open the overrides folder")
        .start_icon_name("folder-open-symbolic")
        .build();
    {
        let dir = paths.overrides_dir();
        let toast = w.toast.clone();
        open.connect_activated(move |_| {
            let uri = gtk::gio::File::for_path(&dir).uri();
            if let Err(e) = gtk::gio::AppInfo::launch_default_for_uri(&uri, gtk::gio::AppLaunchContext::NONE) {
                toast(&format!("Could not open the folder: {e}"));
            }
        });
    }
    g.add(&open);
    page.add(&g);
    let g = adw::PreferencesGroup::builder()
        .title("To keep these settings in your own config.toml")
        .description("Copy the overrides and paste them into your config.toml. Melatonin will not do it for you.")
        .build();
    // Two small text files, read once when the window opens.
    let overrides =
        std::fs::read_to_string(paths.override_config_file()).unwrap_or_else(|_| "# no overrides yet\n".into());
    let own = std::fs::read_to_string(paths.config_file()).unwrap_or_else(|_| {
        "# there is no config.toml yet\n# (melatonin --print-default-config prints a documented one)\n".into()
    });
    let side = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    side.set_homogeneous(true);
    side.append(&text_panel(
        "Changed in Melatonin (overrides)",
        &overrides,
        Some(w.toast.clone()),
    ));
    side.append(&text_panel("Your config.toml", &own, None));
    g.add(&side);
    page.add(&g);
    dialog.add(&page);

    dialog.present(Some(anchor));
}

/// "Problems in your settings files": unknown keys (typos, leftovers from older versions) and renamed ones.
/// None when the files are fine. Read when the window opens (two small files).
fn problems_group(paths: &AppPaths) -> Option<adw::PreferencesGroup> {
    let (rows, error) = match config::load(paths) {
        Ok(l) => (l.notices, None),
        Err(e) => (vec![], Some(e.to_string())),
    };
    if rows.is_empty() && error.is_none() {
        return None;
    }
    let g = adw::PreferencesGroup::builder()
        .title("Problems in your settings files")
        .description("Settings that Melatonin does not recognize, which helps after an update renamed or removed one.")
        .build();
    if let Some(e) = error {
        g.add(
            &adw::ActionRow::builder()
                .title("A settings file could not be read")
                .subtitle(gtk::glib::markup_escape_text(&e))
                .build(),
        );
    }
    for n in rows {
        let title = match &n {
            config::ConfigNotice::Unknown { .. } => "Unknown setting",
            config::ConfigNotice::Renamed { new: Some(_), .. } => "Renamed setting",
            config::ConfigNotice::Renamed { new: None, .. } => "Removed setting",
        };
        let file = n
            .file()
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(gtk::glib::markup_escape_text(&format!("{file}: {}", n.describe())))
            .subtitle_selectable(true)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        g.add(&row);
    }
    Some(g)
}

/// "Clear caches": says what is in the cache, asks first, deletes on a worker thread.
fn caches_group(paths: &AppPaths, toast: &Toast, anchor: &impl IsA<gtk::Widget>) -> adw::PreferencesGroup {
    let kinds = cache::kinds(paths);
    let list: String = kinds
        .iter()
        .map(|k| format!("• {}: {}", k.label, k.description))
        .collect::<Vec<_>>()
        .join("\n");
    let g = adw::PreferencesGroup::builder()
        .title("Caches")
        .description(format!(
            "Stored only to make Melatonin faster, and made again when needed:\n{list}\nYour music, playlists, library database, logs and settings are not touched."
        ))
        .build();
    let button = adw::ButtonRow::builder()
        .title("Clear caches…")
        .start_icon_name("user-trash-symbolic")
        .build();
    let (paths, toast, anchor) = (paths.clone(), toast.clone(), anchor.clone().upcast::<gtk::Widget>());
    button.connect_activated(move |_| {
        let (paths, toast, anchor) = (paths.clone(), toast.clone(), anchor.clone());
        gtk::glib::spawn_future_local(async move {
            // Sizes are read on a worker so a big cover cache never stalls the window.
            let sizes = {
                let paths = paths.clone();
                gtk::gio::spawn_blocking(move || cache::kinds(&paths).iter().map(|k| cache::size_of(&k.dir)).sum::<u64>())
                    .await
                    .unwrap_or(0)
            };
            let body = format!(
                "This deletes about {} of saved covers, lyrics and waveforms. They are made again when needed, so some pages \
                 load slower for a while. Your music is not touched.",
                cache::format_size(sizes)
            );
            let (paths2, toast2) = (paths.clone(), toast.clone());
            super::dialogs::confirm(&anchor, "Clear caches?", &body, "Clear", true, move || {
                let (paths, toast) = (paths2.clone(), toast2.clone());
                gtk::glib::spawn_future_local(async move {
                    let result = gtk::gio::spawn_blocking(move || cache::clear(&AppFs::new(&paths), &paths)).await;
                    match result {
                        Ok(Ok(freed)) => toast(&format!("Caches cleared ({} freed).", cache::format_size(freed))),
                        Ok(Err(e)) => toast(&format!("Could not clear the caches: {e}")),
                        Err(_) => toast("Could not clear the caches."),
                    }
                });
            });
        });
    });
    g.add(&button);
    g
}

/// A read-only text file shown in Settings, optionally with a Copy button.
fn text_panel(title: &str, text: &str, copy_toast: Option<Toast>) -> gtk::Box {
    let col = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let heading = gtk::Label::new(Some(title));
    heading.set_xalign(0.0);
    heading.add_css_class("heading");
    let view = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .cursor_visible(false)
        .wrap_mode(gtk::WrapMode::WordChar)
        .build();
    view.buffer().set_text(text);
    view.update_property(&[gtk::accessible::Property::Label(title)]);
    let scroller = gtk::ScrolledWindow::builder()
        .child(&view)
        .min_content_height(220)
        .vexpand(true)
        .build();
    scroller.add_css_class("card");
    col.append(&heading);
    col.append(&scroller);
    if let Some(toast) = copy_toast {
        let copy = gtk::Button::builder()
            .label("Copy to clipboard")
            .halign(gtk::Align::End)
            .build();
        let text = text.to_string();
        copy.connect_clicked(move |b| {
            b.clipboard().set_text(&text);
            toast("Copied");
        });
        col.append(&copy);
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_a_root_twice_keeps_one_copy() {
        let a = PathBuf::from("/music");
        let roots = roots_with(std::slice::from_ref(&a), Path::new("/more"));
        assert_eq!(roots, [a.clone(), PathBuf::from("/more")]);
        assert_eq!(roots_with(&roots, &a), roots);
    }

    #[test]
    fn theme_names_become_safe_file_names() {
        assert_eq!(theme_slug("My Theme!"), "my-theme");
        assert_eq!(theme_slug("  ../../etc  "), "etc");
        assert_eq!(theme_slug("日本語"), "theme");
        assert_eq!(theme_slug("a  b"), "a-b");
    }

    #[test]
    fn duplicated_themes_get_a_free_name() {
        let taken = ["mine", "mine-2"];
        assert_eq!(unique_slug("mine", |s| taken.contains(&s)), "mine-3");
        assert_eq!(unique_slug("other", |s| taken.contains(&s)), "other");
    }

    #[test]
    fn provider_lists_ignore_blanks() {
        assert_eq!(parse_list(" lrcmux, ,lyrics_ovh ,"), ["lrcmux", "lyrics_ovh"]);
        assert!(parse_list("").is_empty());
    }

    #[test]
    fn libraries_round_trip_through_toml() {
        let libs = vec![
            LibraryDef {
                name: "Main".into(),
                roots: vec!["/m".into(), "/n".into()],
                profile: "jazz".into(),
                folder_profiles: [("/m/Classical".into(), "classical".to_string())].into(),
                ..Default::default()
            },
            LibraryDef {
                name: "Other".into(),
                roots: vec!["/o".into()],
                ..Default::default()
            },
        ];
        let mut doc = toml_edit::DocumentMut::new();
        doc["libraries"] = libraries_item(&libs);
        let back: Config = toml::from_str(&doc.to_string()).unwrap();
        assert_eq!(back.libraries, libs, "{doc}");
    }
}
