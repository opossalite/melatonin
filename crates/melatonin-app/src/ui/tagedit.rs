//! The tag editor window (docs/TAGGING_PLAN.md T5, TAGGING_SPEC §6).
//!
//! Everything the user changes is staged in memory (`EditSession`). Nothing is written until they
//! press "Review and save", read the preview and confirm. The service does the writing.
//!
//! STATUS: fields page (profile fields, mixed values shown as a placeholder), raw tag view
//! (read-only), reorder + "Number by list order", ReplayGain analysis, preview, save with
//! progress, per-file report. Not done: the Artwork page, the Disc page, editing raw ids, chips
//! for multi-value fields (they are typed with ";" between values), activation checkboxes, Ctrl+E.
//! Written without a screen to check it by eye: layout needs a look.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use melatonin_core::edit_session::{self, EditSession, FilePreview};
use melatonin_core::numbering::DiscLayout;
use melatonin_core::profile::Profile;
use melatonin_core::replaygain::{RgOptions, rg_ops};
use melatonin_core::tagedit::{self, Change, EditOp, FieldState, ImageSource, StagedImage};
use melatonin_core::tagmodel::{FileTags, NativeValue};
use melatonin_service::{ArtworkTarget, Event, TagEditCommand};
use melatonin_tagedit::payload::Payload;
use melatonin_tagedit::save::{FileJob, Outcome};

use super::artwork;
use super::ctx::Ctx;
use super::valuelist::ValueList;

/// Fields that hold several values: one row per value (a `ValueList`), never one joined text.
const MULTI: [&str; 4] = ["artist", "albumartist", "genre", "composer"];

// ---------------------------------------------------------------------------
// Pure helpers (tested)
// ---------------------------------------------------------------------------

/// Values as the save preview shows them. Several values are quoted and counted, so two entries never look
/// like one entry that contains a separator.
pub fn join_values(values: &[String]) -> String {
    match values {
        [one] => one.clone(),
        many => format!(
            "{} values: {}",
            many.len(),
            many.iter().map(|v| format!("“{v}”")).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// The values of a single-value field typed in a text box (nothing is split).
pub fn split_values(text: &str) -> Vec<String> {
    let t = text.trim();
    if t.is_empty() { vec![] } else { vec![t.to_owned()] }
}

/// Every tag of a file as text, for the Raw page.
pub fn raw_text(tags: &FileTags) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    if let Some(r) = &tags.read_only_reason {
        let _ = writeln!(out, "This file can't be edited: {r}\n");
    }
    for b in &tags.blocks {
        let _ = writeln!(
            out,
            "── {:?}{}{} ──",
            b.kind,
            b.version.map(|v| format!(" v2.{v}")).unwrap_or_default(),
            if b.editable { "" } else { " (read-only)" }
        );
        for e in &b.entries {
            let vals: Vec<String> = e
                .values
                .iter()
                .map(|v| match v {
                    NativeValue::Binary { len, .. } => format!("‹binary, {len} bytes›"),
                    other => other.as_text().unwrap_or_default(),
                })
                .collect();
            // Several values are listed one by one, so one value that holds "a; b" is not mistaken for two.
            if let [one] = vals.as_slice() {
                let _ = writeln!(out, "{} = {one}", e.id);
            } else {
                let quoted: Vec<String> = vals.iter().map(|v| format!("“{v}”")).collect();
                let _ = writeln!(out, "{} ({} values) = {}", e.id, vals.len(), quoted.join(" · "));
            }
        }
        for p in &b.pictures {
            let _ = writeln!(
                out,
                "picture · type {} · {} · {} bytes{}",
                p.pic_type,
                p.mime,
                p.len,
                match (p.width, p.height) {
                    (Some(w), Some(h)) => format!(" · {w}×{h}"),
                    _ => String::new(),
                }
            );
        }
        out.push('\n');
    }
    out
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The save preview as text (one block per file).
pub fn preview_text(previews: &[FilePreview]) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for p in previews {
        let _ = writeln!(out, "{}", file_name(&p.path));
        if let Some(e) = &p.error {
            let _ = writeln!(out, "  ✗ {e}  (this file will be skipped)");
        }
        for w in &p.warnings {
            let _ = writeln!(out, "  ⚠ {w}");
        }
        for c in &p.changes {
            match c {
                Change::Entry { id, old, new, .. } => {
                    let (o, n) = (join_values(old), join_values(new));
                    let _ = match (old.is_empty(), new.is_empty()) {
                        (true, _) => writeln!(out, "  + {id}: {n}"),
                        (_, true) => writeln!(out, "  − {id}: {o}"),
                        _ => writeln!(out, "  {id}: {o} → {n}"),
                    };
                }
                Change::PictureAdded { picture, .. } => {
                    let _ = writeln!(out, "  + picture ({}, {} bytes)", picture.mime, picture.len);
                }
                Change::PictureRemoved { picture, .. } => {
                    let _ = writeln!(out, "  − picture ({}, {} bytes)", picture.mime, picture.len);
                }
                Change::PictureChanged { new, .. } => {
                    let _ = writeln!(out, "  picture replaced ({}, {} bytes)", new.mime, new.len);
                }
            }
        }
        out.push('\n');
    }
    out
}

/// A short word for each file's outcome, for the result report.
pub fn report_line(path: &Path, outcome: &Outcome) -> String {
    let name = file_name(path);
    match outcome {
        Outcome::Saved { .. } => format!("✓ {name}"),
        Outcome::Skipped(why) => format!("– {name}: skipped. {why}"),
        Outcome::Failed { reason, .. } => format!("✗ {name}: {reason}"),
    }
}

// ---------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------

/// How a field is typed: a text box, or a list of values.
enum FieldInput {
    Text(gtk::Entry),
    List(ValueList),
}

struct FieldRow {
    field: String,
    input: FieldInput,
}

struct Editor {
    ctx: Ctx,
    window: adw::Window,
    profile: Profile,
    /// The track list: tracks grouped into discs. Reordering it renumbers.
    layout: DiscLayout,
    /// What each row of the list is.
    row_map: Vec<RowKind>,
    /// The cover shown on the Fields page, and the note under it.
    cover: gtk::Stack,
    cover_note: gtk::Label,
    /// Where the Artwork page's rows go.
    art_box: gtk::Box,
    /// The files as read (never changed by staging).
    files: BTreeMap<PathBuf, FileTags>,
    baselines: BTreeMap<PathBuf, Payload>,
    session: EditSession,
    selection: Vec<PathBuf>,
    rows: Vec<FieldRow>,
    list: gtk::ListBox,
    list_labels: Vec<gtk::Label>,
    raw: gtk::Label,
    pending: gtk::Label,
    banner: adw::Banner,
    /// Shown while an ID3v2.3 file is selected (or among the files, when nothing is selected).
    id3_banner: adw::Banner,
    toasts: adw::ToastOverlay,
    /// Request ids this window waits for: opening, saving, analyzing.
    open_request: u64,
    save_request: u64,
    analyze_request: u64,
    /// Set while the code (not the user) changes a text box.
    busy: Rc<Cell<bool>>,
}

type Ed = Rc<RefCell<Editor>>;

#[derive(Clone, PartialEq)]
enum RowKind {
    Disc(usize),
    Track(PathBuf),
}

/// What a drop on a row means.
#[derive(Clone)]
enum DropAt {
    Before(PathBuf),
    After(PathBuf),
    DiscStart(usize),
}

const DRAG_PREFIX: &str = "melatonin-edit-row:";

/// Picture types the editor offers (ID3v2 / FLAC picture type numbers).
pub const PICTURE_TYPES: [(u8, &str); 6] = [
    (3, "Front cover"),
    (4, "Back cover"),
    (5, "Leaflet"),
    (6, "Media"),
    (8, "Artist"),
    (0, "Other"),
];

pub fn picture_type_name(t: u8) -> String {
    PICTURE_TYPES
        .iter()
        .find(|(n, _)| *n == t)
        .map_or_else(|| format!("Picture type {t}"), |(_, name)| (*name).to_owned())
}

/// `1.2 MB`, `340 KB`.
pub fn fmt_bytes(n: usize) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{} KB", n / 1024),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

static NEXT_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000_000);
fn request_id() -> u64 {
    NEXT_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Editor {
    /// The tags of a file with the staged changes applied.
    fn current(&self, path: &Path) -> Option<FileTags> {
        let t = self.files.get(path)?;
        match self.session.staged.get(path) {
            Some(ops) => tagedit::apply(t, ops).ok().or_else(|| Some(t.clone())),
            None => Some(t.clone()),
        }
    }

    fn label_for(&self, path: &Path) -> String {
        let Some(t) = self.current(path) else {
            return file_name(path);
        };
        let get = |f: &str| {
            edit_session::locate(&self.profile, &t, f)
                .and_then(|(k, id)| t.texts(k, &id).into_iter().next())
                .unwrap_or_default()
        };
        let (n, title) = (get("tracknumber"), get("title"));
        let n = n.split('/').next().unwrap_or("").to_owned();
        let title = if title.is_empty() { file_name(path) } else { title };
        let dirty = if self.session.staged.contains_key(path) {
            "● "
        } else {
            ""
        };
        format!("{dirty}{n:>3}  {title}")
    }
}

/// Open the editor for `paths` (an album's tracks, or one track). `select` is preselected.
pub fn open(ctx: &Ctx, anchor: &impl IsA<gtk::Widget>, title: &str, paths: Vec<PathBuf>, select: Option<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let profile = ctx.state.borrow().config.profile_for(&paths[0]);
    let window = adw::Window::builder()
        .title(format!("Edit tags: {title}"))
        .default_width(1100)
        .default_height(720)
        .modal(true)
        .build();
    if let Some(root) = anchor.as_ref().root().and_then(|r| r.downcast::<gtk::Window>().ok()) {
        window.set_transient_for(Some(&root));
    }

    // ---- left: tracks ----
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Multiple);
    list.add_css_class("navigation-sidebar");
    list.update_property(&[gtk::accessible::Property::Label("Tracks")]);
    let list_scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let up = gtk::Button::from_icon_name("go-up-symbolic");
    up.set_tooltip_text(Some("Move the selected track up"));
    let down = gtk::Button::from_icon_name("go-down-symbolic");
    down.set_tooltip_text(Some("Move the selected track down"));
    let number = gtk::Button::with_label("Renumber all");
    number.set_tooltip_text(Some(
        "Write track and disc numbers for every track from this list, even those that already match",
    ));
    let add_disc = gtk::Button::with_label("Add disc");
    add_disc.set_tooltip_text(Some("Add an empty disc. Drag tracks onto it."));
    let rm_disc = gtk::Button::from_icon_name("edit-delete-symbolic");
    rm_disc.set_tooltip_text(Some("Remove empty discs"));
    rm_disc.add_css_class("flat");
    let tools = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    tools.set_margin_start(6);
    tools.set_margin_end(6);
    tools.set_margin_top(6);
    tools.set_margin_bottom(6);
    for b in [&up, &down] {
        b.add_css_class("flat");
        tools.append(b);
    }
    tools.append(&add_disc);
    tools.append(&rm_disc);
    tools.append(&number);
    let left = gtk::Box::new(gtk::Orientation::Vertical, 0);
    left.append(&list_scroll);
    left.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    left.append(&tools);
    left.set_width_request(340);

    // ---- right: fields and raw ----
    let busy = Rc::new(Cell::new(false));
    let fields_list = gtk::ListBox::new();
    fields_list.add_css_class("boxed-list");
    fields_list.set_selection_mode(gtk::SelectionMode::None);
    let mut rows = Vec::new();
    for f in &profile.editor_fields {
        let row = adw::ActionRow::builder()
            .title(gtk::glib::markup_escape_text(&label_of(f)))
            .build();
        let input = if MULTI.contains(&f.as_str()) {
            let list = ValueList::new(f);
            list.set_separators(profile.split_separators.clone());
            row.add_suffix(list.widget());
            FieldInput::List(list)
        } else {
            let entry = gtk::Entry::new();
            entry.set_valign(gtk::Align::Center);
            entry.set_hexpand(true);
            entry.set_width_chars(36);
            entry.update_property(&[gtk::accessible::Property::Label(f)]);
            row.add_suffix(&entry);
            FieldInput::Text(entry)
        };
        fields_list.append(&row);
        rows.push(FieldRow {
            field: f.clone(),
            input,
        });
    }
    let fields_page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    fields_page.set_margin_top(12);
    fields_page.set_margin_bottom(12);
    fields_page.set_margin_start(12);
    fields_page.set_margin_end(12);
    // The cover, so the common case needs no second page.
    let cover = artwork::new_art(160);
    cover.set_halign(gtk::Align::Start);
    let cover_note = gtk::Label::new(None);
    cover_note.add_css_class("mel-dim");
    cover_note.set_wrap(true);
    cover_note.set_xalign(0.0);
    let choose_cover = gtk::Button::with_label("Choose cover…");
    let remove_cover = gtk::Button::with_label("Remove cover");
    remove_cover.add_css_class("flat");
    let cover_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    cover_buttons.append(&choose_cover);
    cover_buttons.append(&remove_cover);
    let more_art = gtk::Label::new(Some("More pictures: see the Artwork page."));
    more_art.add_css_class("mel-dim");
    more_art.set_xalign(0.0);
    let cover_text = gtk::Box::new(gtk::Orientation::Vertical, 6);
    cover_text.set_valign(gtk::Align::Center);
    cover_text.set_hexpand(true);
    cover_text.append(&cover_note);
    cover_text.append(&cover_buttons);
    cover_text.append(&more_art);
    let cover_row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    cover_row.append(&cover);
    cover_row.append(&cover_text);
    let hint = gtk::Label::new(Some(
        "Only fields you type in are changed. A box that says “different values” leaves each track as it is until you type.",
    ));
    hint.add_css_class("mel-dim");
    hint.set_wrap(true);
    hint.set_xalign(0.0);
    fields_page.append(&cover_row);
    fields_page.append(&hint);
    fields_page.append(&fields_list);
    let restyle = gtk::Button::with_label("Store artists as set for each file type");
    restyle.set_halign(gtk::Align::Start);
    restyle.set_tooltip_text(Some(
        "Write artists the way your profile says for each file type (separate entries, joined, or joined plus an \
         ARTISTS list). Nothing is written until you save.",
    ));
    fields_page.append(&restyle);
    let rg = gtk::Button::with_label("Analyze ReplayGain");
    rg.set_halign(gtk::Align::Start);
    rg.set_tooltip_text(Some("Measure loudness of all tracks and stage the ReplayGain tags"));
    fields_page.append(&rg);
    let fields_scroll = gtk::ScrolledWindow::builder().child(&fields_page).vexpand(true).build();

    let raw = gtk::Label::new(None);
    raw.set_xalign(0.0);
    raw.set_yalign(0.0);
    raw.set_selectable(true);
    raw.add_css_class("monospace");
    raw.set_margin_top(12);
    raw.set_margin_start(12);
    raw.set_margin_end(12);
    raw.set_margin_bottom(12);
    let raw_scroll = gtk::ScrolledWindow::builder().child(&raw).vexpand(true).build();

    let art_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    art_box.set_margin_top(12);
    art_box.set_margin_bottom(12);
    art_box.set_margin_start(12);
    art_box.set_margin_end(12);
    let art_scroll = gtk::ScrolledWindow::builder().child(&art_box).vexpand(true).build();

    let stack = adw::ViewStack::new();
    stack.add_titled(&fields_scroll, Some("fields"), "Fields");
    stack.add_titled(&art_scroll, Some("art"), "Artwork");
    stack.add_titled(&raw_scroll, Some("raw"), "Raw tags");
    let switcher = adw::ViewSwitcher::builder()
        .stack(&stack)
        .policy(adw::ViewSwitcherPolicy::Wide)
        .build();

    // ---- header ----
    let pending = gtk::Label::new(Some("No changes"));
    pending.add_css_class("mel-dim");
    let save = gtk::Button::with_label("Review and save");
    save.add_css_class("suggested-action");
    // No close button in the corner: Cancel (and Escape) close the window, asking first when there are edits.
    let cancel = gtk::Button::with_label("Cancel");
    let header = adw::HeaderBar::new();
    header.set_show_end_title_buttons(false);
    header.set_title_widget(Some(&switcher));
    header.pack_start(&pending);
    header.pack_end(&save);
    header.pack_end(&cancel);
    let banner = adw::Banner::new("");
    banner.set_revealed(false);
    let id3_banner = adw::Banner::new(
        "This file uses ID3v2.3, which is older than ID3v2.4 and cannot store several values in one tag.",
    );
    id3_banner.set_revealed(false);

    let split = gtk::Paned::new(gtk::Orientation::Horizontal);
    split.set_start_child(Some(&left));
    split.set_end_child(Some(&stack));
    split.set_resize_start_child(false);
    split.set_shrink_start_child(false);
    split.set_position(340);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&banner);
    body.append(&id3_banner);
    split.set_vexpand(true);
    body.append(&split);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&body));
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&toasts));
    window.set_content(Some(&view));

    let request = request_id();
    let ed: Ed = Rc::new(RefCell::new(Editor {
        ctx: ctx.clone(),
        window: window.clone(),
        profile,
        layout: DiscLayout::default(),
        row_map: vec![],
        cover: cover.clone(),
        cover_note: cover_note.clone(),
        art_box: art_box.clone(),
        files: BTreeMap::new(),
        baselines: BTreeMap::new(),
        session: EditSession::default(),
        selection: vec![],
        rows,
        list: list.clone(),
        list_labels: vec![],
        raw: raw.clone(),
        pending: pending.clone(),
        banner: banner.clone(),
        id3_banner: id3_banner.clone(),
        toasts: toasts.clone(),
        open_request: request,
        save_request: 0,
        analyze_request: 0,
        busy: busy.clone(),
    }));

    // Typing stages a change.
    {
        let rows_count = ed.borrow().rows.len();
        for i in 0..rows_count {
            let (ed2, busy) = (ed.clone(), busy.clone());
            match &ed.borrow().rows[i].input {
                FieldInput::Text(entry) => {
                    entry.connect_changed(move |e| {
                        if !busy.get() {
                            stage_typed(&ed2, i, split_values(&e.text()));
                        }
                    });
                }
                FieldInput::List(list) => list.connect_changed(move |values| stage_typed(&ed2, i, values)),
            }
        }
    }
    {
        let ed2 = ed.clone();
        list.connect_selected_rows_changed(move |l| {
            let idx: Vec<usize> = l.selected_rows().iter().map(|r| r.index() as usize).collect();
            {
                let mut e = ed2.borrow_mut();
                let sel: Vec<PathBuf> = idx
                    .iter()
                    .filter_map(|i| match e.row_map.get(*i) {
                        Some(RowKind::Track(p)) => Some(p.clone()),
                        _ => None,
                    })
                    .collect();
                e.selection = sel;
            }
            refresh_fields(&ed2);
        });
    }
    {
        let ed2 = ed.clone();
        up.connect_clicked(move |_| move_selected(&ed2, -1));
        let ed2 = ed.clone();
        down.connect_clicked(move |_| move_selected(&ed2, 1));
        let ed2 = ed.clone();
        number.connect_clicked(move |_| number_by_order(&ed2));
        let ed2 = ed.clone();
        add_disc.connect_clicked(move |_| {
            ed2.borrow_mut().layout.add_disc();
            let sel = ed2.borrow().selection.clone();
            rebuild_list(&ed2, &sel);
        });
        let ed2 = ed.clone();
        rm_disc.connect_clicked(move |_| {
            ed2.borrow_mut().layout.remove_empty();
            renumber_auto(&ed2);
            let sel = ed2.borrow().selection.clone();
            rebuild_list(&ed2, &sel);
        });
        let ed2 = ed.clone();
        choose_cover.connect_clicked(move |_| {
            pick_image(&ed2, |ed, img| {
                let n = stage_cover(ed, &img);
                if n == 0 {
                    toast(ed, "These files can't hold a picture.");
                }
            })
        });
        let ed2 = ed.clone();
        remove_cover.connect_clicked(move |_| remove_front_cover(&ed2));
        let ed2 = ed.clone();
        rg.connect_clicked(move |_| analyze_replaygain(&ed2));
        let ed2 = ed.clone();
        restyle.connect_clicked(move |_| restyle_artists(&ed2));
        let ed2 = ed.clone();
        save.connect_clicked(move |_| review(&ed2));
        let w = window.clone();
        cancel.connect_clicked(move |_| w.close());
        let esc = gtk::ShortcutController::new();
        esc.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::CallbackAction::new({
                let w = window.clone();
                move |_, _| {
                    w.close();
                    gtk::glib::Propagation::Stop
                }
            })),
        ));
        window.add_controller(esc);
    }
    {
        let ed2 = ed.clone();
        window.connect_close_request(move |w| {
            if !ed2.borrow().session.is_dirty() {
                return gtk::glib::Propagation::Proceed;
            }
            let w2 = w.clone();
            super::dialogs::confirm(
                w,
                "Discard your changes?",
                "The tags you edited have not been saved.",
                "Discard",
                true,
                move || {
                    w2.destroy();
                },
            );
            gtk::glib::Propagation::Stop
        });
    }
    // Service events.
    {
        let (ed2, weak) = (ed.clone(), window.downgrade());
        ctx.subscribe(move |ev| {
            if weak.upgrade().is_none() {
                return false;
            }
            on_event(&ed2, ev, select.as_ref());
            true
        });
    }
    ctx.handle.tagedit(TagEditCommand::Open { request, paths });
    banner.set_title("Reading the files…");
    banner.set_revealed(true);
    window.present();
}

fn label_of(field: &str) -> String {
    let mut c = field.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

fn update_pending(ed: &Ed) {
    let e = ed.borrow();
    let n = e.session.pending_count();
    e.pending.set_text(&match (n, e.session.pending_files()) {
        (0, _) => "No changes".to_owned(),
        (n, f) => format!(
            "{n} change{} in {f} file{}",
            if n == 1 { "" } else { "s" },
            if f == 1 { "" } else { "s" }
        ),
    });
    for (i, kind) in e.row_map.iter().enumerate() {
        if let (RowKind::Track(p), Some(l)) = (kind, e.list_labels.get(i)) {
            l.set_text(&e.label_for(p));
        }
    }
}

fn rebuild_list(ed: &Ed, reselect: &[PathBuf]) {
    let (list, layout) = {
        let e = ed.borrow();
        (e.list.clone(), e.layout.clone())
    };
    list.unselect_all();
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
    let (mut labels, mut map) = (Vec::new(), Vec::new());
    let show_headers = layout.discs.len() > 1;
    for (d, tracks) in layout.discs.iter().enumerate() {
        if show_headers || tracks.is_empty() {
            let l = gtk::Label::new(Some(&if tracks.is_empty() {
                format!("Disc {} (empty: drag tracks here)", d + 1)
            } else {
                format!("Disc {}", d + 1)
            }));
            l.add_css_class("mel-subtitle");
            l.set_xalign(0.0);
            l.set_margin_top(8);
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&l));
            row.set_selectable(false);
            row.set_activatable(false);
            row.add_controller(drop_controller(ed, DropAt::DiscStart(d), &row));
            list.append(&row);
            labels.push(l);
            map.push(RowKind::Disc(d));
        }
        for p in tracks {
            let l = gtk::Label::new(None);
            l.set_xalign(0.0);
            l.add_css_class("monospace");
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&l));
            let drag = gtk::DragSource::new();
            drag.set_actions(gtk::gdk::DragAction::MOVE);
            let text = p.to_str().map(|t| format!("{DRAG_PREFIX}{t}"));
            drag.connect_prepare(move |_, _, _| {
                text.as_ref()
                    .map(|t| gtk::gdk::ContentProvider::for_value(&t.to_value()))
            });
            row.add_controller(drag);
            row.add_controller(drop_controller(ed, DropAt::Before(p.clone()), &row));
            list.append(&row);
            labels.push(l);
            map.push(RowKind::Track(p.clone()));
        }
    }
    {
        let mut e = ed.borrow_mut();
        e.list_labels = labels;
        e.row_map = map.clone();
    }
    update_pending(ed);
    for (i, kind) in map.iter().enumerate() {
        if let RowKind::Track(p) = kind
            && reselect.contains(p)
            && let Some(row) = list.row_at_index(i as i32)
        {
            list.select_row(Some(&row));
        }
    }
}

/// Mark where a drop on `row` would land with a line above or below it (never a highlight on the whole row).
fn show_drop_line(row: &gtk::ListBoxRow, below: Option<bool>) {
    row.remove_css_class("mel-drop-above");
    row.remove_css_class("mel-drop-below");
    match below {
        Some(true) => row.add_css_class("mel-drop-below"),
        Some(false) => row.add_css_class("mel-drop-above"),
        None => {}
    }
}

/// A row that accepts a dragged track. A drop on its upper half lands before it, on its lower half after it
/// (a disc heading: at the start of the disc). A line shows which while dragging.
fn drop_controller(ed: &Ed, at: DropAt, row: &gtk::ListBoxRow) -> gtk::DropTarget {
    let drop = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
    let ed = ed.clone();
    let lower = {
        let (row, at) = (row.downgrade(), at.clone());
        move |y: f64| match (row.upgrade(), &at) {
            (_, DropAt::DiscStart(_)) => true,
            (Some(row), _) => y >= f64::from(row.height()) / 2.0,
            (None, _) => false,
        }
    };
    {
        let (row, lower) = (row.downgrade(), lower.clone());
        drop.connect_motion(move |_, _, y| {
            if let Some(row) = row.upgrade() {
                show_drop_line(&row, Some(lower(y)));
            }
            gtk::gdk::DragAction::MOVE
        });
    }
    {
        let row = row.downgrade();
        drop.connect_leave(move |_| {
            if let Some(row) = row.upgrade() {
                show_drop_line(&row, None);
            }
        });
    }
    let row = row.downgrade();
    drop.connect_drop(move |_, value, _, y| {
        if let Some(row) = row.upgrade() {
            show_drop_line(&row, None);
        }
        let at = match (&at, lower(y)) {
            (DropAt::Before(p), true) => DropAt::After(p.clone()),
            (at, _) => at.clone(),
        };
        let Some(path) = value
            .get::<String>()
            .ok()
            .and_then(|t| t.strip_prefix(DRAG_PREFIX).map(PathBuf::from))
        else {
            return false;
        };
        // The rows are rebuilt by the drop, so wait until this drop is over.
        let ed = ed.clone();
        gtk::glib::idle_add_local_once(move || drop_on(&ed, path, &at));
        true
    });
    drop
}

fn drop_on(ed: &Ed, dragged: PathBuf, at: &DropAt) {
    let moved = {
        let mut e = ed.borrow_mut();
        match at {
            DropAt::Before(t) => e.layout.move_before(&dragged, t),
            DropAt::After(t) => e.layout.move_after(&dragged, t),
            DropAt::DiscStart(d) => e.layout.move_to(&dragged, *d, 0),
        }
    };
    if moved {
        renumber_auto(ed);
        rebuild_list(ed, &[dragged]);
        refresh_fields(ed);
    }
}

/// After the list changed: stage the numbers it implies (when the profile numbers automatically).
fn renumber_auto(ed: &Ed) {
    {
        let mut e = ed.borrow_mut();
        let Editor {
            profile,
            files,
            layout,
            session,
            ..
        } = &mut *e;
        if profile.numbering.automatic {
            edit_session::apply_numbering(profile, files, layout, session, false);
        }
    }
    update_pending(ed);
}

fn refresh_fields(ed: &Ed) {
    // Work out what each box shows, then set the boxes with no borrow held.
    let (updates, raw, busy) = {
        let e = ed.borrow();
        let cur: Vec<FileTags> = e.selection.iter().filter_map(|p| e.current(p)).collect();
        let updates: Vec<(usize, FieldState)> = e
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| (i, edit_session::field_state(&e.profile, cur.iter(), &r.field)))
            .collect();
        let raw = e
            .selection
            .first()
            .and_then(|p| e.files.get(p))
            .map(raw_text)
            .unwrap_or_default();
        // The warning about old ID3 tags covers the selected files, or every file when none is selected.
        let shown: Vec<&FileTags> = if e.selection.is_empty() {
            e.files.values().collect()
        } else {
            e.selection.iter().filter_map(|p| e.files.get(p)).collect()
        };
        let old = shown.iter().filter(|t| edit_session::is_id3v23(t)).count();
        e.id3_banner.set_title(&match (old, shown.len()) {
            (1, 1) => "This file uses ID3v2.3, which is older than ID3v2.4 and cannot store several values in one tag."
                .to_owned(),
            (n, _) => format!(
                "{n} of these files use ID3v2.3, which is older than ID3v2.4 and cannot store several values in one tag."
            ),
        });
        e.id3_banner.set_revealed(old > 0);
        (updates, raw, e.busy.clone())
    };
    busy.set(true);
    {
        let e = ed.borrow();
        for (i, state) in updates {
            let mixed = format!(
                "‹{} different values›",
                if let FieldState::Mixed { distinct } = &state {
                    *distinct
                } else {
                    0
                }
            );
            match (&e.rows[i].input, state) {
                (FieldInput::Text(entry), FieldState::Same(v)) => {
                    entry.set_text(&v.join(" "));
                    entry.set_placeholder_text(None);
                }
                (FieldInput::Text(entry), FieldState::Mixed { .. }) => {
                    entry.set_text("");
                    entry.set_placeholder_text(Some(&mixed));
                }
                (FieldInput::Text(entry), FieldState::Absent) => {
                    entry.set_text("");
                    entry.set_placeholder_text(None);
                }
                (FieldInput::List(list), FieldState::Same(v)) => list.set_values(&v),
                (FieldInput::List(list), FieldState::Mixed { .. }) => list.set_mixed(&mixed),
                (FieldInput::List(list), FieldState::Absent) => list.set_values(&[]),
            }
        }
    }
    busy.set(false);
    ed.borrow().raw.set_text(&raw);
    refresh_cover(ed);
    refresh_artwork(ed);
}

/// Choose an image file, read it off the UI thread, and hand the staged image to `then`.
fn pick_image(ed: &Ed, then: impl FnOnce(&Ed, StagedImage) + 'static) {
    let window = ed.borrow().window.clone();
    let dialog = gtk::FileDialog::builder().title("Choose an image").build();
    let ed = ed.clone();
    dialog.open(Some(&window), gtk::gio::Cancellable::NONE, move |res| {
        let Some(path) = res.ok().and_then(|f| f.path()) else {
            return;
        };
        gtk::glib::spawn_future_local(async move {
            let read = gtk::gio::spawn_blocking(move || {
                melatonin_tagedit::pictures::stage_image_file(&path).map_err(|e| e.to_string())
            })
            .await;
            match read {
                Ok(Ok(img)) => then(&ed, img),
                Ok(Err(e)) => toast(&ed, &format!("Can't use that image: {e}")),
                Err(_) => toast(&ed, "Reading the image failed."),
            }
        });
    });
}

/// The files an action on the selection applies to: the selection, or every track if none is selected.
fn targets(e: &Editor) -> Vec<PathBuf> {
    if e.selection.is_empty() {
        e.layout.paths()
    } else {
        e.selection.clone()
    }
}

fn stage_cover(ed: &Ed, image: &StagedImage) -> usize {
    let n = {
        let mut e = ed.borrow_mut();
        let paths = targets(&e);
        let Editor { files, session, .. } = &mut *e;
        let chosen: Vec<(&Path, &FileTags)> = paths
            .iter()
            .filter_map(|p| files.get(p).map(|t| (p.as_path(), t)))
            .collect();
        edit_session::set_front_cover(session, &chosen, image)
    };
    after_art_change(ed);
    n
}

fn remove_front_cover(ed: &Ed) {
    {
        let mut e = ed.borrow_mut();
        let paths = targets(&e);
        let Editor { files, session, .. } = &mut *e;
        for p in paths {
            let Some(t) = files.get(&p) else { continue };
            edit_session::remove_front_cover(session, &p, t);
        }
    }
    after_art_change(ed);
}

fn after_art_change(ed: &Ed) {
    update_pending(ed);
    refresh_cover(ed);
    refresh_artwork(ed);
}

/// The staged front-cover image of a file, if the user chose one.
fn staged_cover_file(session: &EditSession, path: &Path) -> Option<PathBuf> {
    session.staged.get(path)?.iter().rev().find_map(|op| match op {
        EditOp::AddPicture { pic_type: 3, image, .. }
        | EditOp::ReplacePicture {
            pic_type: 3,
            image: Some(image),
            ..
        } => match &image.source {
            ImageSource::File(f) => Some(f.clone()),
            ImageSource::Embedded { .. } => None,
        },
        _ => None,
    })
}

fn refresh_cover(ed: &Ed) {
    let (ctx, first, cover, note, staged_file, removed) = {
        let e = ed.borrow();
        let first = e
            .selection
            .first()
            .cloned()
            .or_else(|| e.layout.paths().into_iter().next());
        let Some(first) = first else { return };
        let removed = e.files.get(&first).is_some_and(|t| {
            edit_session::primary_block(t)
                .and_then(|k| t.block(k))
                .and_then(|b| b.pictures.iter().position(|x| x.pic_type == 3))
                .is_some_and(|i| {
                    edit_session::picture_staged(&e.session, &first, t, i) == edit_session::PictureStaged::Removed
                })
        });
        let staged_file = staged_cover_file(&e.session, &first);
        (
            e.ctx.clone(),
            first,
            e.cover.clone(),
            e.cover_note.clone(),
            staged_file,
            removed,
        )
    };
    let n = ed.borrow().selection.len();
    let whose = if n > 1 {
        format!(
            "Cover of {}. Changes apply to the {n} selected tracks.",
            file_name(&first)
        )
    } else {
        format!("Cover of {}.", file_name(&first))
    };
    if let Some(f) = staged_file {
        note.set_text(&format!("{whose} New cover chosen (not saved yet)."));
        let ticket = format!("staged:{}", f.display());
        cover.set_widget_name(&ticket);
        cover.set_visible_child_name("none");
        let weak = cover.downgrade();
        gtk::glib::spawn_future_local(async move {
            let tex = gtk::gio::spawn_blocking(move || gtk::gdk::Texture::from_filename(&f).ok()).await;
            let (Ok(Some(tex)), Some(cover)) = (tex, weak.upgrade()) else {
                return;
            };
            if cover.widget_name() == ticket
                && let Some(pic) = cover.child_by_name("art").and_downcast::<gtk::Picture>()
            {
                pic.set_paintable(Some(&tex));
                cover.set_visible_child_name("art");
            }
        });
    } else if removed {
        note.set_text(&format!("{whose} The cover will be removed."));
        cover.set_widget_name("removed");
        cover.set_visible_child_name("none");
    } else {
        note.set_text(&whose);
        artwork::show(&ctx.art, &cover, ArtworkTarget::Track(first), 192);
    }
}

/// The Artwork page: every picture of the selected tracks, grouped by content.
fn refresh_artwork(ed: &Ed) {
    let (art_box, groups, staged_adds) = {
        let e = ed.borrow();
        let paths = targets(&e);
        // (type, sha) -> (first picture, files holding it)
        let mut groups: Vec<(melatonin_core::tagmodel::NativePicture, Vec<PathBuf>)> = Vec::new();
        for p in &paths {
            let Some(t) = e.files.get(p) else { continue };
            let Some(block) = edit_session::primary_block(t).and_then(|k| t.block(k)) else {
                continue;
            };
            for pic in &block.pictures {
                match groups
                    .iter_mut()
                    .find(|(g, _)| g.pic_type == pic.pic_type && g.sha256 == pic.sha256)
                {
                    Some((_, v)) => {
                        if !v.contains(p) {
                            v.push(p.clone());
                        }
                    }
                    None => groups.push((pic.clone(), vec![p.clone()])),
                }
            }
        }
        let mut adds: Vec<(u8, String, usize)> = Vec::new();
        for p in &paths {
            for op in e.session.staged.get(p).into_iter().flatten() {
                if let EditOp::AddPicture { pic_type, image, .. } = op {
                    let name = match &image.source {
                        ImageSource::File(f) => file_name(f),
                        ImageSource::Embedded { file, .. } => file_name(file),
                    };
                    match adds.iter_mut().find(|(t, n, _)| t == pic_type && *n == name) {
                        Some((_, _, c)) => *c += 1,
                        None => adds.push((*pic_type, name, 1)),
                    }
                }
            }
        }
        (e.art_box.clone(), (groups, paths.len()), adds)
    };
    while let Some(c) = art_box.first_child() {
        art_box.remove(&c);
    }
    let (groups, total) = groups;
    let intro = gtk::Label::new(Some(
        "Pictures embedded in the selected tracks. Nothing here changes a file until you save.",
    ));
    intro.add_css_class("mel-dim");
    intro.set_wrap(true);
    intro.set_xalign(0.0);
    art_box.append(&intro);
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    for (pic, holders) in &groups {
        let state = {
            let e = ed.borrow();
            let mut st = edit_session::PictureStaged::Untouched;
            for p in holders {
                if let Some(t) = e.files.get(p)
                    && let Some(i) = picture_index(t, pic)
                {
                    let s = edit_session::picture_staged(&e.session, p, t, i);
                    if s != edit_session::PictureStaged::Untouched {
                        st = s;
                    }
                }
            }
            st
        };
        let dims = match (pic.width, pic.height) {
            (Some(w), Some(h)) => format!(" · {w}×{h}"),
            _ => String::new(),
        };
        let suffix = match state {
            edit_session::PictureStaged::Untouched => "",
            edit_session::PictureStaged::Replaced => " · will be replaced",
            edit_session::PictureStaged::Removed => " · will be removed",
        };
        let row = adw::ActionRow::builder()
            .title(gtk::glib::markup_escape_text(&picture_type_name(pic.pic_type)))
            .subtitle(gtk::glib::markup_escape_text(&format!(
                "{}{dims} · {} · {} · in {} of {total} track(s){suffix}",
                pic.mime,
                fmt_bytes(pic.len),
                &pic.sha256[..8.min(pic.sha256.len())],
                holders.len()
            )))
            .build();
        let replace = gtk::Button::with_label("Replace…");
        replace.set_valign(gtk::Align::Center);
        let remove = gtk::Button::with_label(if state == edit_session::PictureStaged::Untouched {
            "Remove"
        } else {
            "Undo"
        });
        remove.set_valign(gtk::Align::Center);
        row.add_suffix(&replace);
        row.add_suffix(&remove);
        list.append(&row);
        {
            let (ed, pic, holders) = (ed.clone(), pic.clone(), holders.clone());
            remove.connect_clicked(move |_| {
                {
                    let mut e = ed.borrow_mut();
                    let Editor { files, session, .. } = &mut *e;
                    for p in &holders {
                        let Some(t) = files.get(p) else { continue };
                        let Some(i) = picture_index(t, &pic) else { continue };
                        if edit_session::picture_staged(session, p, t, i) == edit_session::PictureStaged::Untouched {
                            edit_session::remove_picture(session, p, t, i);
                        } else {
                            edit_session::unstage_picture(session, p, t, i);
                        }
                    }
                }
                after_art_change(&ed);
            });
        }
        {
            let (ed, pic, holders) = (ed.clone(), pic.clone(), holders.clone());
            replace.connect_clicked(move |_| {
                let (pic, holders) = (pic.clone(), holders.clone());
                pick_image(&ed, move |ed, img| {
                    {
                        let mut e = ed.borrow_mut();
                        let Editor { files, session, .. } = &mut *e;
                        for p in &holders {
                            let Some(t) = files.get(p) else { continue };
                            if let Some(i) = picture_index(t, &pic) {
                                edit_session::replace_picture(session, p, t, i, &img);
                            }
                        }
                    }
                    after_art_change(ed);
                });
            });
        }
    }
    if groups.is_empty() {
        let none = gtk::Label::new(Some("The selected tracks have no embedded pictures."));
        none.set_xalign(0.0);
        art_box.append(&none);
    } else {
        art_box.append(&list);
    }
    for (t, name, n) in staged_adds {
        let l = gtk::Label::new(Some(&format!(
            "+ {} from {name} (to {n} track(s), not saved yet)",
            picture_type_name(t)
        )));
        l.set_xalign(0.0);
        art_box.append(&l);
    }
    // Add a picture of a chosen type.
    let names: Vec<&str> = PICTURE_TYPES.iter().map(|(_, n)| *n).collect();
    let kinds = gtk::DropDown::from_strings(&names);
    super::readable::dropdown(&kinds);
    kinds.set_tooltip_text(Some("Type of the new picture"));
    let add = gtk::Button::with_label("Add image…");
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    bar.append(&kinds);
    bar.append(&add);
    bar.set_halign(gtk::Align::Start);
    art_box.append(&bar);
    let ed2 = ed.clone();
    add.connect_clicked(move |_| {
        let pic_type = PICTURE_TYPES[kinds.selected() as usize % PICTURE_TYPES.len()].0;
        pick_image(&ed2, move |ed, img| {
            {
                let mut e = ed.borrow_mut();
                let paths = targets(&e);
                let Editor { files, session, .. } = &mut *e;
                for p in paths {
                    if let Some(t) = files.get(&p) {
                        if pic_type == 3 {
                            edit_session::set_front_cover(session, &[(p.as_path(), t)], &img);
                        } else {
                            edit_session::add_picture(session, &p, t, pic_type, &img);
                        }
                    }
                }
            }
            after_art_change(ed);
        });
    });
}

/// Index of the picture with the same type and content in a file's block.
fn picture_index(tags: &FileTags, pic: &melatonin_core::tagmodel::NativePicture) -> Option<usize> {
    edit_session::primary_block(tags)
        .and_then(|k| tags.block(k))
        .and_then(|b| {
            b.pictures
                .iter()
                .position(|x| x.pic_type == pic.pic_type && x.sha256 == pic.sha256)
        })
}

fn stage_typed(ed: &Ed, row: usize, values: Vec<String>) {
    {
        let mut e = ed.borrow_mut();
        let Editor {
            profile,
            files,
            session,
            selection,
            rows,
            ..
        } = &mut *e;
        let Some(r) = rows.get(row) else { return };
        let chosen: Vec<(&Path, &FileTags)> = selection
            .iter()
            .filter_map(|p| files.get(p).map(|t| (p.as_path(), t)))
            .collect();
        session.stage_field(profile, &chosen, &r.field, &values);
    }
    update_pending(ed);
}

fn move_selected(ed: &Ed, delta: isize) {
    let moved = {
        let mut e = ed.borrow_mut();
        if e.selection.len() != 1 {
            return;
        }
        let p = e.selection[0].clone();
        if !e.layout.move_by(&p, delta) {
            return;
        }
        p
    };
    renumber_auto(ed);
    rebuild_list(ed, &[moved]);
    refresh_fields(ed);
}

fn number_by_order(ed: &Ed) {
    {
        let mut e = ed.borrow_mut();
        let Editor {
            profile,
            files,
            layout,
            session,
            ..
        } = &mut *e;
        edit_session::apply_numbering(profile, files, layout, session, true);
    }
    update_pending(ed);
    refresh_fields(ed);
}

fn analyze_replaygain(ed: &Ed) {
    let (ctx, request, tracks) = {
        let mut e = ed.borrow_mut();
        e.analyze_request = request_id();
        (e.ctx.clone(), e.analyze_request, e.layout.paths())
    };
    ed.borrow().banner.set_title("Measuring loudness…");
    ed.borrow().banner.set_revealed(true);
    ctx.handle.tagedit(TagEditCommand::AnalyzeReplayGain {
        request,
        tracks,
        album: true,
    });
}

/// Stage every file's artists in the form the profile says for its file type.
fn restyle_artists(ed: &Ed) {
    let n = {
        let mut e = ed.borrow_mut();
        let Editor {
            profile,
            files,
            session,
            ..
        } = &mut *e;
        edit_session::restyle_all(profile, files, session, &["artist", "albumartist"])
    };
    update_pending(ed);
    refresh_fields(ed);
    toast(
        ed,
        &if n == 0 {
            "Every file already stores its artists as your profile says.".to_owned()
        } else {
            format!("Artists will be stored as your profile says in {n} file(s). Review and save to apply.")
        },
    );
}

fn toast(ed: &Ed, text: &str) {
    ed.borrow().toasts.add_toast(adw::Toast::new(text));
}

fn review(ed: &Ed) {
    let (previews, window) = {
        let e = ed.borrow();
        (
            edit_session::preview(&e.profile, &e.files, &e.session),
            e.window.clone(),
        )
    };
    if previews.is_empty() {
        toast(ed, "Nothing to save.");
        return;
    }
    let savable = previews.iter().filter(|p| p.error.is_none()).count();
    let dialog = adw::AlertDialog::new(
        Some(&format!(
            "Save changes to {savable} file{}?",
            if savable == 1 { "" } else { "s" }
        )),
        Some("Your music files are rewritten with the new tags. The audio is checked against the original afterwards."),
    );
    let text = gtk::Label::new(Some(&preview_text(&previews)));
    text.set_xalign(0.0);
    text.set_selectable(true);
    text.add_css_class("monospace");
    let scroll = gtk::ScrolledWindow::builder()
        .child(&text)
        .min_content_height(240)
        .max_content_height(420)
        .min_content_width(520)
        .build();
    dialog.set_extra_child(Some(&scroll));
    dialog.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
    dialog.set_response_enabled("save", savable > 0);
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_close_response("cancel");
    let ed2 = ed.clone();
    dialog.connect_response(Some("save"), move |_, _| start_save(&ed2));
    dialog.present(Some(&window));
}

fn start_save(ed: &Ed) {
    let (ctx, request, jobs) = {
        let mut e = ed.borrow_mut();
        e.save_request = request_id();
        let bad: Vec<PathBuf> = edit_session::preview(&e.profile, &e.files, &e.session)
            .into_iter()
            .filter(|p| p.error.is_some())
            .map(|p| p.path)
            .collect();
        let jobs: Vec<FileJob> = e
            .session
            .staged
            .iter()
            .filter(|(p, _)| !bad.contains(p))
            .map(|(p, ops)| FileJob {
                path: p.clone(),
                ops: ops.clone(),
                baseline: e.baselines.get(p).cloned(),
                proceed_despite_warning: false,
                upgrade_id3v24: e
                    .files
                    .get(p)
                    .is_some_and(|t| edit_session::needs_id3v24_upgrade(&e.profile, t, ops)),
            })
            .collect();
        (e.ctx.clone(), e.save_request, jobs)
    };
    {
        let e = ed.borrow();
        e.window.set_sensitive(false);
        e.banner.set_title("Saving…");
        e.banner.set_revealed(true);
    }
    ctx.handle.tagedit(TagEditCommand::Save {
        request,
        jobs,
        external: vec![],
    });
}

fn on_event(ed: &Ed, ev: &Event, select: Option<&PathBuf>) {
    match ev {
        Event::TagEditOpened { request, files } if *request == ed.borrow().open_request => {
            let mut failed = Vec::new();
            {
                let mut e = ed.borrow_mut();
                for f in files {
                    match &f.tags {
                        Ok(t) => {
                            e.files.insert(f.path.clone(), t.clone());
                            match &f.baseline {
                                Some(b) => {
                                    e.baselines.insert(f.path.clone(), b.clone());
                                }
                                None => {
                                    e.baselines.remove(&f.path);
                                }
                            }
                        }
                        Err(why) => failed.push(format!("{}: {why}", file_name(&f.path))),
                    }
                }
                // The list follows the numbers the tags have now, including staged ones.
                let numbered: Vec<(PathBuf, u32, u32)> = e
                    .files
                    .keys()
                    .map(|p| {
                        let tags = e.current(p).unwrap_or_else(|| e.files[p].clone());
                        let (disc, track) = edit_session::current_numbers(&e.profile, &tags);
                        (p.clone(), disc, track)
                    })
                    .collect();
                e.layout = DiscLayout::from_files(&numbered);
            }
            let wanted: Vec<PathBuf> = match select {
                Some(p) => vec![p.clone()],
                None => ed.borrow().layout.paths(),
            };
            rebuild_list(ed, &wanted);
            let e = ed.borrow();
            if failed.is_empty() {
                e.banner.set_revealed(false);
            } else {
                e.banner
                    .set_title(&format!("Some files can't be opened. {}", failed.join(" · ")));
                e.banner.set_revealed(true);
            }
        }
        Event::TagSaveProgress { done, total, .. } if ed.borrow().save_request != 0 => {
            ed.borrow().banner.set_title(&format!("Saving… {done} of {total}"));
        }
        Event::TagSaveFinished { request, reports, .. } if *request == ed.borrow().save_request => {
            let (saved, window): (Vec<PathBuf>, _) = {
                let mut e = ed.borrow_mut();
                e.save_request = 0;
                let saved: Vec<PathBuf> = reports
                    .iter()
                    .filter(|r| matches!(r.outcome, Outcome::Saved { .. }))
                    .map(|r| r.path.clone())
                    .collect();
                for p in &saved {
                    e.session.clear_file(p);
                }
                e.window.set_sensitive(true);
                e.banner.set_revealed(false);
                // Read the saved files again so the editor shows what is on disk now.
                if !saved.is_empty() {
                    e.open_request = request_id();
                    e.ctx.handle.tagedit(TagEditCommand::Open {
                        request: e.open_request,
                        paths: saved.clone(),
                    });
                }
                (saved, e.window.clone())
            };
            let lines: Vec<String> = reports.iter().map(|r| report_line(&r.path, &r.outcome)).collect();
            let problems = reports.len() - saved.len();
            let d = adw::AlertDialog::new(
                Some(if problems == 0 { "Saved" } else { "Saved, with problems" }),
                Some(&format!("{} of {} files saved.", saved.len(), reports.len())),
            );
            let l = gtk::Label::new(Some(&lines.join("\n")));
            l.set_xalign(0.0);
            l.set_selectable(true);
            let s = gtk::ScrolledWindow::builder()
                .child(&l)
                .min_content_height(80)
                .max_content_height(320)
                .propagate_natural_height(true)
                .build();
            d.set_extra_child(Some(&s));
            d.add_response("ok", "OK");
            d.present(Some(&window));
            update_pending(ed);
            refresh_fields(ed);
        }
        Event::ReplayGainProgress { done, total } if ed.borrow().analyze_request != 0 => {
            ed.borrow()
                .banner
                .set_title(&format!("Measuring loudness… {done} of {total}"));
        }
        Event::ReplayGainAnalyzed {
            request,
            tracks,
            album,
            cancelled,
        } if *request == ed.borrow().analyze_request => {
            {
                let mut e = ed.borrow_mut();
                e.analyze_request = 0;
                e.banner.set_revealed(false);
            }
            if *cancelled {
                return;
            }
            let album_values = album.as_ref().and_then(|a| a.as_ref().ok()).copied();
            let mut failed = 0;
            {
                let mut e = ed.borrow_mut();
                let Editor { files, session, .. } = &mut *e;
                for t in tracks {
                    match (&t.result, files.get(&t.path)) {
                        (Ok(v), Some(tags)) => {
                            for op in rg_ops(tags, Some(*v), album_values, RgOptions::default()) {
                                session.stage(&t.path, op);
                            }
                        }
                        (Err(_), _) => failed += 1,
                        _ => {}
                    }
                }
            }
            if failed > 0 {
                toast(ed, &format!("{failed} track(s) could not be measured."));
            }
            update_pending(ed);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use melatonin_core::tagmodel::{AudioFormat, NativeEntry, TagBlock, TagKind};

    #[test]
    fn typed_text_becomes_one_value_and_the_preview_tells_one_from_two() {
        assert_eq!(split_values("  "), Vec::<String>::new());
        // Text is never split silently: what the user sees is what is saved.
        assert_eq!(split_values("A; B"), ["A; B"]);
        assert_eq!(join_values(&["A; B".into()]), "A; B");
        assert_eq!(join_values(&["A".into(), "B".into()]), "2 values: “A”, “B”");
    }

    #[test]
    fn raw_text_lists_every_id_and_marks_binary_data() {
        let mut b = TagBlock::new(TagKind::Vorbis);
        b.entries.push(NativeEntry {
            id: "TITLE".into(),
            values: vec![NativeValue::Text("x".into())],
            editable: true,
        });
        b.entries.push(NativeEntry {
            id: "BLOB".into(),
            values: vec![NativeValue::Binary {
                len: 9,
                sha256: String::new(),
            }],
            editable: false,
        });
        let t = FileTags {
            format: AudioFormat::Flac,
            blocks: vec![b],
            read_only_reason: None,
            preservation_warning: None,
        };
        let s = raw_text(&t);
        assert!(s.contains("TITLE = x"), "{s}");
        assert!(s.contains("BLOB = ‹binary, 9 bytes›"), "{s}");
    }

    #[test]
    fn raw_text_tells_one_value_with_a_semicolon_from_two_values() {
        let mut b = TagBlock::new(TagKind::Vorbis);
        b.entries.push(NativeEntry {
            id: "ARTIST".into(),
            values: vec![NativeValue::Text("aldn; glaive".into())],
            editable: true,
        });
        b.entries.push(NativeEntry {
            id: "ALBUMARTIST".into(),
            values: vec![NativeValue::Text("aldn".into()), NativeValue::Text("glaive".into())],
            editable: true,
        });
        let t = FileTags {
            format: AudioFormat::Flac,
            blocks: vec![b],
            read_only_reason: None,
            preservation_warning: None,
        };
        let s = raw_text(&t);
        assert!(s.contains("ARTIST = aldn; glaive"), "{s}");
        assert!(s.contains("ALBUMARTIST (2 values) = “aldn” · “glaive”"), "{s}");
    }

    #[test]
    fn the_preview_text_shows_old_and_new() {
        let p = FilePreview {
            path: "/m/a.flac".into(),
            changes: vec![
                Change::Entry {
                    block: TagKind::Vorbis,
                    id: "ALBUM".into(),
                    old: vec!["A".into()],
                    new: vec!["B".into()],
                },
                Change::Entry {
                    block: TagKind::Vorbis,
                    id: "GENRE".into(),
                    old: vec![],
                    new: vec!["Rock".into()],
                },
            ],
            warnings: vec!["careful".into()],
            error: None,
        };
        let s = preview_text(&[p]);
        assert!(
            s.contains("a.flac")
                && s.contains("ALBUM: A → B")
                && s.contains("+ GENRE: Rock")
                && s.contains("⚠ careful"),
            "{s}"
        );
    }

    #[test]
    fn report_lines_say_what_happened() {
        let p = Path::new("/m/a.flac");
        assert_eq!(
            report_line(p, &Outcome::Skipped("read-only".into())),
            "– a.flac: skipped. read-only"
        );
        assert!(
            report_line(
                p,
                &Outcome::Failed {
                    reason: "disk full".into(),
                    after_commit: false
                }
            )
            .starts_with("✗ a.flac: disk full")
        );
    }

    #[test]
    fn picture_names_and_sizes_read_well() {
        assert_eq!(picture_type_name(3), "Front cover");
        assert_eq!(picture_type_name(17), "Picture type 17");
        assert_eq!(fmt_bytes(900), "900 B");
        assert_eq!(fmt_bytes(340 * 1024), "340 KB");
        assert_eq!(fmt_bytes(3 * 1024 * 1024 / 2), "1.5 MB");
    }
}
