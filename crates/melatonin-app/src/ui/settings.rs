//! Settings window (plan 8.2). Every change is written to `overrides/config.toml` (never to
//! `~/.config/melatonin`) and then reloaded, so the app and the services pick it up at once.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use melatonin_core::config::{self, Config, ReplayGainMode};
use melatonin_core::fs_safety::AppFs;
use melatonin_core::theme;
use melatonin_service::LibraryCommand;

use super::ctx::Ctx;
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

fn array(items: &[String]) -> toml_edit::Item {
    let mut a = toml_edit::Array::new();
    for i in items {
        a.push(i.as_str());
    }
    toml_edit::value(a)
}

#[derive(Clone)]
struct Writer {
    state: Shared,
    reloader: Rc<Reloader>,
    toast: Rc<dyn Fn(&str)>,
}

impl Writer {
    fn set(&self, key: &[&str], value: toml_edit::Item) {
        let paths = self.state.borrow().paths.clone();
        match config::write_override(&AppFs::new(&paths), &paths, key, value) {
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
            "Ignore hidden folders",
            "Skip folders whose name starts with a dot.",
            cfg.library.exclude_hidden,
            &["library", "exclude_hidden"],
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

    // ---- Playback ----
    let page = adw::PreferencesPage::builder()
        .title("Playback")
        .icon_name("media-playback-start-symbolic")
        .build();
    let g = adw::PreferencesGroup::builder().title("Volume").build();
    let rg = adw::ComboRow::builder()
        .title("Volume levelling (ReplayGain)")
        .subtitle("Plays quiet and loud songs at a similar volume.")
        .model(&gtk::StringList::new(&["Off", "Per track", "Per album"]))
        .selected(match cfg.playback.replaygain {
            ReplayGainMode::Off => 0,
            ReplayGainMode::Track => 1,
            ReplayGainMode::Album => 2,
        })
        .build();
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
        "Lower the volume when levelling would distort.",
        cfg.playback.clipping_prevention,
        &["playback", "clipping_prevention"],
    );
    page.add(&g);
    let g = adw::PreferencesGroup::builder().title("Output").build();
    switch(
        &g,
        &w,
        "Bit-perfect output",
        "Sends the music unchanged. Turns off volume levelling and the volume slider.",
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
    let sep = adw::EntryRow::builder()
        .title("Between several artists")
        .text(&cfg.interface.artist_separator)
        .build();
    {
        let w = w.clone();
        sep.connect_apply(move |e| w.set(&["interface", "artist_separator"], toml_edit::value(e.text().as_str())));
        sep.set_show_apply_button(true);
    }
    g.add(&sep);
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
        f64::from(cfg.interface.spectrum_height),
        &["interface", "spectrum_height"],
        true,
    );
    switch(
        &g,
        &w,
        "Keep playing when the window is closed",
        "Closing hides the window. Quit with Ctrl+Q.",
        cfg.interface.close_to_background,
        &["interface", "close_to_background"],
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
}
