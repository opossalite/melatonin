//! The tag editor window (docs/TAGGING_PLAN.md T5, TAGGING_SPEC §6).
//!
//! Everything the user changes is staged in memory (`EditSession`). Nothing is written until they
//! press "Review and save…", read the preview and confirm. The service does the writing.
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
use melatonin_core::numbering::{self, Slot};
use melatonin_core::profile::Profile;
use melatonin_core::replaygain::{RgOptions, rg_ops};
use melatonin_core::tagedit::{self, Change, FieldState};
use melatonin_core::tagmodel::{FileTags, NativeValue, TagKind};
use melatonin_service::{Event, TagEditCommand};
use melatonin_tagedit::payload::Payload;
use melatonin_tagedit::save::{FileJob, Outcome};

use super::ctx::Ctx;

/// Fields that hold several values, typed with ";" between them.
const MULTI: [&str; 4] = ["artist", "albumartist", "genre", "composer"];

// ---------------------------------------------------------------------------
// Pure helpers (tested)
// ---------------------------------------------------------------------------

/// What the editor shows in a text box for these values, and back.
pub fn join_values(values: &[String]) -> String {
    values.join("; ")
}

pub fn split_values(text: &str, multi: bool) -> Vec<String> {
    let t = text.trim();
    if t.is_empty() {
        vec![]
    } else if multi {
        t.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    } else {
        vec![t.to_owned()]
    }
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
            let _ = writeln!(out, "{} = {}", e.id, vals.join("; "));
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

struct FieldRow {
    field: String,
    multi: bool,
    entry: gtk::Entry,
}

struct Editor {
    ctx: Ctx,
    window: adw::Window,
    profile: Profile,
    /// Display order.
    order: Vec<PathBuf>,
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
    toasts: adw::ToastOverlay,
    /// Request ids this window waits for: opening, saving, analysing.
    open_request: u64,
    save_request: u64,
    analyze_request: u64,
    /// Set while the code (not the user) changes a text box.
    busy: Rc<Cell<bool>>,
}

type Ed = Rc<RefCell<Editor>>;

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
    let number = gtk::Button::with_label("Number by list order");
    number.set_tooltip_text(Some("Stage track and disc numbers that follow this list"));
    let tools = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    tools.set_margin_start(6);
    tools.set_margin_end(6);
    tools.set_margin_top(6);
    tools.set_margin_bottom(6);
    for b in [&up, &down] {
        b.add_css_class("flat");
        tools.append(b);
    }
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
        let multi = MULTI.contains(&f.as_str());
        let entry = gtk::Entry::new();
        entry.set_valign(gtk::Align::Center);
        entry.set_hexpand(true);
        entry.set_width_chars(36);
        entry.update_property(&[gtk::accessible::Property::Label(f)]);
        let row = adw::ActionRow::builder()
            .title(gtk::glib::markup_escape_text(&label_of(f)))
            .build();
        row.add_suffix(&entry);
        fields_list.append(&row);
        rows.push(FieldRow {
            field: f.clone(),
            multi,
            entry,
        });
    }
    let fields_page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    fields_page.set_margin_top(12);
    fields_page.set_margin_bottom(12);
    fields_page.set_margin_start(12);
    fields_page.set_margin_end(12);
    let hint = gtk::Label::new(Some(
        "Only fields you type in are changed. A box that says “different values” leaves each track as it is until you type.",
    ));
    hint.add_css_class("mel-dim");
    hint.set_wrap(true);
    hint.set_xalign(0.0);
    fields_page.append(&hint);
    fields_page.append(&fields_list);
    let rg = gtk::Button::with_label("Analyse ReplayGain");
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

    let stack = adw::ViewStack::new();
    stack.add_titled(&fields_scroll, Some("fields"), "Fields");
    stack.add_titled(&raw_scroll, Some("raw"), "Raw tags");
    let switcher = adw::ViewSwitcher::builder()
        .stack(&stack)
        .policy(adw::ViewSwitcherPolicy::Wide)
        .build();

    // ---- header ----
    let pending = gtk::Label::new(Some("No changes"));
    pending.add_css_class("mel-dim");
    let save = gtk::Button::with_label("Review and save…");
    save.add_css_class("suggested-action");
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&switcher));
    header.pack_start(&pending);
    header.pack_end(&save);
    let banner = adw::Banner::new("");
    banner.set_revealed(false);

    let split = gtk::Paned::new(gtk::Orientation::Horizontal);
    split.set_start_child(Some(&left));
    split.set_end_child(Some(&stack));
    split.set_resize_start_child(false);
    split.set_shrink_start_child(false);
    split.set_position(340);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&banner);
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
        order: paths.clone(),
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
            let entry = ed.borrow().rows[i].entry.clone();
            let (ed2, busy) = (ed.clone(), busy.clone());
            entry.connect_changed(move |e| {
                if busy.get() {
                    return;
                }
                stage_typed(&ed2, i, &e.text());
            });
        }
    }
    {
        let ed2 = ed.clone();
        list.connect_selected_rows_changed(move |l| {
            let idx: Vec<usize> = l.selected_rows().iter().map(|r| r.index() as usize).collect();
            {
                let mut e = ed2.borrow_mut();
                e.selection = idx.iter().filter_map(|i| e.order.get(*i).cloned()).collect();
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
        rg.connect_clicked(move |_| analyze_replaygain(&ed2));
        let ed2 = ed.clone();
        save.connect_clicked(move |_| review(&ed2));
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
    for (i, p) in e.order.iter().enumerate() {
        if let Some(l) = e.list_labels.get(i) {
            l.set_text(&e.label_for(p));
        }
    }
}

fn rebuild_list(ed: &Ed, reselect: &[PathBuf]) {
    let (list, order) = {
        let e = ed.borrow();
        (e.list.clone(), e.order.clone())
    };
    list.unselect_all();
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
    let mut labels = Vec::new();
    for _ in &order {
        let l = gtk::Label::new(None);
        l.set_xalign(0.0);
        l.add_css_class("monospace");
        list.append(&l);
        labels.push(l);
    }
    ed.borrow_mut().list_labels = labels;
    update_pending(ed);
    for (i, p) in order.iter().enumerate() {
        if reselect.contains(p)
            && let Some(row) = list.row_at_index(i as i32)
        {
            list.select_row(Some(&row));
        }
    }
}

fn refresh_fields(ed: &Ed) {
    // Work out what each box shows, then set the boxes with no borrow held.
    let (updates, raw, busy) = {
        let e = ed.borrow();
        let cur: Vec<FileTags> = e.selection.iter().filter_map(|p| e.current(p)).collect();
        let updates: Vec<(gtk::Entry, String, String)> = e
            .rows
            .iter()
            .map(|r| match edit_session::field_state(&e.profile, cur.iter(), &r.field) {
                FieldState::Same(v) => (r.entry.clone(), join_values(&v), String::new()),
                FieldState::Mixed { distinct } => {
                    (r.entry.clone(), String::new(), format!("‹{distinct} different values›"))
                }
                FieldState::Absent => (r.entry.clone(), String::new(), String::new()),
            })
            .collect();
        let raw = e
            .selection
            .first()
            .and_then(|p| e.files.get(p))
            .map(raw_text)
            .unwrap_or_default();
        (updates, raw, e.busy.clone())
    };
    busy.set(true);
    for (entry, text, placeholder) in updates {
        entry.set_text(&text);
        entry.set_placeholder_text(Some(&placeholder));
    }
    busy.set(false);
    ed.borrow().raw.set_text(&raw);
}

fn stage_typed(ed: &Ed, row: usize, text: &str) {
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
        let values = split_values(text, r.multi);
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
        let Some(i) = e.order.iter().position(|x| *x == p) else {
            return;
        };
        let j = i as isize + delta;
        if j < 0 || j as usize >= e.order.len() {
            return;
        }
        e.order.swap(i, j as usize);
        p
    };
    rebuild_list(ed, &[moved]);
}

fn disc_of(t: &FileTags, profile: &Profile) -> u32 {
    edit_session::locate(profile, t, "discnumber")
        .and_then(|(k, id)| t.texts(k, &id).into_iter().next())
        .and_then(|s| s.split('/').next().and_then(|n| n.trim().parse().ok()))
        .unwrap_or(1)
}

fn number_by_order(ed: &Ed) {
    {
        let mut e = ed.borrow_mut();
        let Editor {
            profile,
            files,
            session,
            order,
            ..
        } = &mut *e;
        let slots: Vec<Slot> = order
            .iter()
            .filter_map(|p| {
                files.get(p).map(|t| Slot {
                    path: p.clone(),
                    disc: disc_of(t, profile),
                })
            })
            .collect();
        let numbers = numbering::renumber(&slots, &profile.numbering, &BTreeMap::new());
        let multi_disc = slots.iter().any(|s| s.disc > 1);
        for s in &slots {
            let (Some(v), Some(t)) = (numbers.get(&s.path), files.get(&s.path)) else {
                continue;
            };
            let kind = edit_session::primary_block(t).unwrap_or(TagKind::Vorbis);
            let (track, disc, _warn) = numbering::for_kind(kind, v, &profile.numbering, s.disc);
            let one = [(s.path.as_path(), t)];
            session.stage_field(profile, &one, "tracknumber", &[track]);
            if let Some(d) = disc
                && (multi_disc || !t.texts_of_field(profile, "discnumber").is_empty())
            {
                session.stage_field(profile, &one, "discnumber", &[d]);
            }
        }
    }
    update_pending(ed);
    refresh_fields(ed);
}

trait FieldTexts {
    fn texts_of_field(&self, profile: &Profile, field: &str) -> Vec<String>;
}
impl FieldTexts for FileTags {
    fn texts_of_field(&self, profile: &Profile, field: &str) -> Vec<String> {
        edit_session::locate(profile, self, field)
            .map(|(k, id)| self.texts(k, &id))
            .unwrap_or_default()
    }
}

fn analyze_replaygain(ed: &Ed) {
    let (ctx, request, tracks) = {
        let mut e = ed.borrow_mut();
        e.analyze_request = request_id();
        (e.ctx.clone(), e.analyze_request, e.order.clone())
    };
    ed.borrow().banner.set_title("Measuring loudness…");
    ed.borrow().banner.set_revealed(true);
    ctx.handle.tagedit(TagEditCommand::AnalyzeReplayGain {
        request,
        tracks,
        album: true,
    });
}

fn toast(ed: &Ed, text: &str) {
    ed.borrow().toasts.add_toast(adw::Toast::new(text));
}

fn review(ed: &Ed) {
    let (previews, window) = {
        let e = ed.borrow();
        (edit_session::preview(&e.files, &e.session), e.window.clone())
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
        let bad: Vec<PathBuf> = edit_session::preview(&e.files, &e.session)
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
                let Editor { order, files, .. } = &mut *e;
                order.retain(|p| files.contains_key(p));
            }
            let first = select.cloned().or_else(|| ed.borrow().order.first().cloned());
            rebuild_list(ed, &first.into_iter().collect::<Vec<_>>());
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
    use melatonin_core::tagmodel::{AudioFormat, NativeEntry, TagBlock};

    #[test]
    fn typed_text_becomes_values() {
        assert_eq!(split_values("  ", false), Vec::<String>::new());
        assert_eq!(split_values("A; B ;; C", true), ["A", "B", "C"]);
        assert_eq!(split_values("A; B", false), ["A; B"]);
        assert_eq!(join_values(&["A".into(), "B".into()]), "A; B");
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
}
