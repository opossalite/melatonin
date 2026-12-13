//! Playlists page (plan 7.4): one level of the playlist tree as cards, folders first. Folders
//! open in the same page (the back arrow goes up one level). Managed playlists can be created,
//! renamed, deleted and dragged onto a folder to move them; playlists from library folders are
//! read-only here (their edits live in overrides, see the playlist page).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio};
use melatonin_playlists::PlaylistNode;
use melatonin_playlists::discovery::{NodeKind, RootKind};
use melatonin_service::{ArtworkTarget, Event, PlaylistCommand};

use crate::ui::artwork;
use crate::ui::ctx::Ctx;
use crate::ui::dialogs;
use crate::ui::nav::Route;
use crate::ui::router::Page;

const CARD_ART: i32 = 192;

/// The nodes shown for `folder` (`None` = top level). An unknown folder shows nothing.
pub fn children_of(tree: &[PlaylistNode], folder: Option<&Path>) -> Vec<PlaylistNode> {
    fn find<'a>(nodes: &'a [PlaylistNode], path: &Path) -> Option<&'a PlaylistNode> {
        nodes.iter().find_map(|n| {
            if n.path == path {
                Some(n)
            } else {
                find(&n.children, path)
            }
        })
    }
    match folder {
        None => tree.to_vec(),
        Some(f) => find(tree, f).map(|n| n.children.clone()).unwrap_or_default(),
    }
}

/// The folder that contains `folder` in the tree (`None` = the top level).
pub fn parent_of(tree: &[PlaylistNode], folder: &Path) -> Option<PathBuf> {
    fn find(nodes: &[PlaylistNode], target: &Path, parent: Option<&Path>) -> Option<Option<PathBuf>> {
        for n in nodes {
            if n.path == target {
                return Some(parent.map(Path::to_path_buf));
            }
            if let Some(found) = find(&n.children, target, Some(&n.path)) {
                return Some(found);
            }
        }
        None
    }
    find(tree, folder, None).flatten()
}

pub fn build(ctx: &Ctx, folder: Option<&Path>) -> Page {
    let folder: Option<PathBuf> = folder.map(Path::to_path_buf);

    // ---- header ----
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bar.set_margin_start(16);
    bar.set_margin_end(16);
    bar.set_margin_top(8);
    bar.set_margin_bottom(4);
    if let Some(f) = &folder {
        let up = gtk::Button::from_icon_name("go-up-symbolic");
        up.add_css_class("flat");
        up.set_tooltip_text(Some("Up one level"));
        let (ctx, f) = (ctx.clone(), f.clone());
        up.connect_clicked(move |_| {
            let parent = parent_of(&ctx.tree.borrow(), &f);
            ctx.navigate(Route::Playlists(parent));
        });
        bar.append(&up);
    }
    let title = gtk::Label::new(None);
    title.add_css_class("mel-title-xl");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    bar.append(&title);
    let new_playlist = gtk::Button::with_label("New playlist");
    let new_folder = gtk::Button::with_label("New folder");
    let import = gtk::Button::with_label("Import…");
    for b in [&new_playlist, &new_folder, &import] {
        b.add_css_class("flat");
        bar.append(b);
    }

    let flow = gtk::FlowBox::new();
    flow.add_css_class("mel-content");
    flow.set_selection_mode(gtk::SelectionMode::Single);
    flow.set_homogeneous(true);
    flow.set_max_children_per_line(12);
    flow.set_min_children_per_line(2);
    // One click selects, a double click (or Enter) opens.
    flow.set_activate_on_single_click(false);
    flow.set_valign(gtk::Align::Start);
    flow.set_margin_start(8);
    flow.set_margin_end(8);
    let empty = adw::StatusPage::builder()
        .icon_name("view-list-symbolic")
        .title("No playlists here")
        .description("Create one, import an .m3u or .pls file, or put playlists in a “Playlists” folder inside your music folder.")
        .build();
    let stack = gtk::Stack::new();
    let scroller = gtk::ScrolledWindow::builder()
        .child(&flow)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    stack.add_named(&scroller, Some("cards"));
    stack.add_named(&empty, Some("empty"));

    // Where new things go: inside this folder when it is managed, else the managed root.
    let target_dir = {
        let (ctx, folder) = (ctx.clone(), folder.clone());
        Rc::new(move || {
            let managed = ctx.managed_dir();
            match &folder {
                Some(f) if f.starts_with(&managed) => f.clone(),
                _ => managed,
            }
        })
    };
    // A playlist created from this page opens right away.
    let open_next_created = Rc::new(Cell::new(false));
    {
        let (ctx, dir, flag) = (ctx.clone(), target_dir.clone(), open_next_created.clone());
        new_playlist.connect_clicked(move |b| {
            let (ctx, dir, flag) = (ctx.clone(), dir.clone(), flag.clone());
            dialogs::ask_text(b, "New playlist", "", "Create", move |name| {
                flag.set(true);
                ctx.handle.playlists(PlaylistCommand::Create {
                    folder: dir(),
                    name,
                    entries: vec![],
                });
            });
        });
    }
    {
        let (ctx, dir) = (ctx.clone(), target_dir.clone());
        new_folder.connect_clicked(move |b| {
            let (ctx, dir) = (ctx.clone(), dir.clone());
            dialogs::ask_text(b, "New folder", "", "Create", move |name| {
                ctx.handle
                    .playlists(PlaylistCommand::CreateFolder { parent: dir(), name });
            });
        });
    }
    {
        let (ctx, dir) = (ctx.clone(), target_dir.clone());
        import.connect_clicked(move |b| {
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Playlists (.m3u, .m3u8, .pls)"));
            for pat in ["*.m3u", "*.m3u8", "*.pls"] {
                filter.add_pattern(pat);
            }
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let chooser = gtk::FileDialog::builder()
                .title("Import playlist")
                .filters(&filters)
                .build();
            let (ctx, dir) = (ctx.clone(), dir.clone());
            let window = b.root().and_downcast::<gtk::Window>();
            chooser.open(window.as_ref(), gio::Cancellable::NONE, move |r| {
                if let Some(source) = r.ok().and_then(|f| f.path()) {
                    ctx.handle.playlists(PlaylistCommand::Import { source, folder: dir() });
                }
            });
        });
    }

    // ---- content ----
    let nodes: Rc<RefCell<Vec<PlaylistNode>>> = Rc::default();
    let render = {
        let (ctx, flow, stack, title, nodes, folder) = (
            ctx.clone(),
            flow.clone(),
            stack.clone(),
            title.clone(),
            nodes.clone(),
            folder.clone(),
        );
        Rc::new(move || {
            let tree = ctx.tree.borrow();
            let list = children_of(&tree, folder.as_deref());
            title.set_text(&match &folder {
                Some(f) => find_name(&tree, f).unwrap_or_else(|| "Playlists".into()),
                None => "Playlists".into(),
            });
            flow.remove_all();
            for (i, n) in list.iter().enumerate() {
                let card = node_card(&ctx, n, i);
                flow.append(&card);
            }
            stack.set_visible_child_name(if list.is_empty() { "empty" } else { "cards" });
            // The cards are new, so their mosaics must be asked for again (the tree changing rebuilds them).
            for n in list.iter().filter(|n| n.kind == NodeKind::Playlist) {
                ctx.handle.playlists(PlaylistCommand::Load(n.path.clone()));
            }
            *nodes.borrow_mut() = list;
        })
    };
    render();
    {
        let (ctx, nodes) = (ctx.clone(), nodes.clone());
        flow.connect_child_activated(move |_, child| {
            let Some(n) = nodes.borrow().get(child.index() as usize).cloned() else {
                return;
            };
            ctx.navigate(match n.kind {
                NodeKind::Folder => Route::Playlists(Some(n.path)),
                NodeKind::Playlist => Route::Playlist(n.path),
            });
        });
    }
    {
        let weak = flow.downgrade();
        let (ctx2, render, flag) = (ctx.clone(), render.clone(), open_next_created);
        ctx.subscribe(move |ev| {
            let Some(flow) = weak.upgrade() else { return false };
            match ev {
                Event::PlaylistsTree(_) => render(),
                Event::PlaylistCreated(path) if flag.replace(false) => ctx2.navigate(Route::Playlist(path.clone())),
                Event::PlaylistLoaded(view) => fill_mosaic(&ctx2, &flow, &view.playlist.original, view),
                _ => {}
            }
            true
        });
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&bar);
    root.append(&stack);
    {
        // A click anywhere that is not a card unselects.
        let click = gtk::GestureClick::new();
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (flow, root_w) = (flow.clone(), root.clone());
        click.connect_pressed(move |gesture, _, x, y| {
            let mut in_cell = false;
            let mut w = root_w.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(cur) = w {
                in_cell |= cur.is::<gtk::FlowBoxChild>();
                if cur.has_css_class("mel-card") {
                    return;
                }
                w = cur.parent();
            }
            // A click on the gap around a card is "outside": it must not select the card. Clicks on the bar
            // above (sort menu...) are left alone.
            if in_cell {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
            flow.unselect_all();
        });
        root.add_controller(click);
    }
    Page {
        widget: root.upcast(),
        scroll: Some(scroller.vadjustment()),
    }
}

fn find_name(tree: &[PlaylistNode], path: &Path) -> Option<String> {
    tree.iter().find_map(|n| {
        if n.path == path {
            Some(n.name.clone())
        } else {
            find_name(&n.children, path)
        }
    })
}

/// A playlist's tracks arrived: request its mosaic for the card showing it.
fn fill_mosaic(ctx: &Ctx, flow: &gtk::FlowBox, path: &Path, view: &melatonin_service::PlaylistView) {
    let tracks: Vec<PathBuf> = view.playlist.entries.iter().filter_map(|e| e.path.clone()).collect();
    let mut child = flow.first_child();
    while let Some(c) = child {
        if let Some(fc) = c.downcast_ref::<gtk::FlowBoxChild>()
            && fc.widget_name().as_str() == path.to_string_lossy()
            && let Some(card) = fc.child().and_downcast::<gtk::Box>()
            && let Some(art) = card.first_child().and_downcast::<gtk::Stack>()
        {
            artwork::show_with(
                &ctx.art,
                &art,
                ArtworkTarget::Playlist(path.to_path_buf()),
                CARD_ART as u32,
                Some(tracks.clone()),
            );
        }
        child = c.next_sibling();
    }
}

fn node_card(ctx: &Ctx, n: &PlaylistNode, index: usize) -> gtk::FlowBoxChild {
    let managed = n.root_kind == RootKind::Managed;
    let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    card.add_css_class("mel-card");
    card.set_margin_top(8);
    card.set_margin_bottom(8);
    card.set_margin_start(8);
    card.set_margin_end(8);
    card.set_width_request(CARD_ART);
    let art = match n.kind {
        NodeKind::Folder => artwork::new_art_icon(CARD_ART, "folder-symbolic"),
        NodeKind::Playlist => artwork::new_art_icon(CARD_ART, "view-list-symbolic"),
    };
    card.append(&art);
    let name = gtk::Label::new(Some(&n.name));
    name.add_css_class("mel-title");
    let sub_text = if n.duplicate_name {
        n.location_hint.clone()
    } else if n.kind == NodeKind::Playlist && !managed {
        "From your music folder".to_string()
    } else {
        String::new()
    };
    let sub = gtk::Label::new(Some(&sub_text));
    sub.add_css_class("mel-dim");
    for l in [&name, &sub] {
        l.set_xalign(0.5);
        l.set_justify(gtk::Justification::Center);
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        l.set_max_width_chars(1);
        l.set_hexpand(true);
        card.append(l);
    }
    let child = gtk::FlowBoxChild::new();
    child.set_child(Some(&card));
    // The mosaic fill finds its card by the playlist path.
    child.set_widget_name(&n.path.to_string_lossy());
    let _ = index;

    if managed {
        attach_actions(ctx, &child, n);
        attach_drag_and_drop(ctx, &child, n);
        if n.kind == NodeKind::Playlist {
            let (ctx, original) = (ctx.clone(), n.path.clone());
            child.add_controller(crate::ui::dnd::drop_target(move |items| {
                ctx.handle.playlists(PlaylistCommand::Append {
                    original: original.clone(),
                    paths: items.into_iter().map(|(p, _)| p).collect(),
                });
                true
            }));
        }
    }
    child
}

fn attach_actions(ctx: &Ctx, child: &gtk::FlowBoxChild, n: &PlaylistNode) {
    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_SECONDARY);
    let (ctx, n, weak) = (ctx.clone(), n.clone(), child.downgrade());
    click.connect_pressed(move |_, _, x, y| {
        let Some(child) = weak.upgrade() else { return };
        let pop = gtk::Popover::new();
        pop.set_parent(&child);
        pop.set_has_arrow(false);
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let rename = gtk::Button::with_label("Rename…");
        let delete = gtk::Button::with_label("Delete");
        for b in [&rename, &delete] {
            b.add_css_class("flat");
            col.append(b);
        }
        {
            let (ctx, n, pop, child) = (ctx.clone(), n.clone(), pop.clone(), child.clone());
            rename.connect_clicked(move |_| {
                pop.popdown();
                let (ctx, path) = (ctx.clone(), n.path.clone());
                dialogs::ask_text(&child, "Rename", &n.name, "Rename", move |name| {
                    ctx.handle.playlists(PlaylistCommand::Rename {
                        path: path.clone(),
                        name,
                    });
                });
            });
        }
        {
            let (ctx, n, pop, child) = (ctx.clone(), n.clone(), pop.clone(), child.clone());
            delete.connect_clicked(move |_| {
                pop.popdown();
                let (ctx, path) = (ctx.clone(), n.path.clone());
                let (what, body) = match n.kind {
                    NodeKind::Folder => ("folder", "Only empty folders can be deleted."),
                    NodeKind::Playlist => ("playlist", "The tracks themselves are not touched."),
                };
                dialogs::confirm(
                    &child,
                    &format!("Delete the {what} “{}”?", n.name),
                    body,
                    "Delete",
                    true,
                    move || {
                        ctx.handle.playlists(PlaylistCommand::Delete(path.clone()));
                    },
                );
            });
        }
        pop.set_child(Some(&col));
        pop.connect_closed(|p| {
            let p = p.clone();
            gtk::glib::idle_add_local_once(move || p.unparent());
        });
        pop.popup();
    });
    child.add_controller(click);
}

/// Playlists can be dragged onto folders; folders accept drops (moving only works for managed
/// items, which are the only ones that get a drag source).
fn attach_drag_and_drop(ctx: &Ctx, child: &gtk::FlowBoxChild, n: &PlaylistNode) {
    let drag = gtk::DragSource::new();
    drag.set_actions(gdk::DragAction::MOVE);
    let path = n.path.to_string_lossy().into_owned();
    drag.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&path.to_value())));
    child.add_controller(drag);
    if n.kind == NodeKind::Folder {
        let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
        let (ctx, folder) = (ctx.clone(), n.path.clone());
        drop.connect_drop(move |_, value, _, _| {
            let Ok(dragged) = value.get::<String>() else {
                return false;
            };
            let dragged = PathBuf::from(dragged);
            if dragged == folder {
                return false;
            }
            ctx.handle.playlists(PlaylistCommand::Move {
                path: dragged,
                folder: folder.clone(),
            });
            true
        });
        child.add_controller(drop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(path: &str, kind: NodeKind, children: Vec<PlaylistNode>) -> PlaylistNode {
        PlaylistNode {
            path: path.into(),
            name: path.rsplit('/').next().unwrap().into(),
            kind,
            root_kind: RootKind::Managed,
            duplicate_name: false,
            location_hint: String::new(),
            children,
        }
    }

    fn tree() -> Vec<PlaylistNode> {
        vec![
            node(
                "/m/Rock",
                NodeKind::Folder,
                vec![
                    node(
                        "/m/Rock/Metal",
                        NodeKind::Folder,
                        vec![node("/m/Rock/Metal/Heavy", NodeKind::Playlist, vec![])],
                    ),
                    node("/m/Rock/Classic", NodeKind::Playlist, vec![]),
                ],
            ),
            node("/m/Mix", NodeKind::Playlist, vec![]),
        ]
    }

    #[test]
    fn children_and_parents() {
        let t = tree();
        assert_eq!(children_of(&t, None).len(), 2);
        let rock: Vec<String> = children_of(&t, Some("/m/Rock".as_ref()))
            .into_iter()
            .map(|n| n.name)
            .collect();
        assert_eq!(rock, ["Metal", "Classic"]);
        assert!(children_of(&t, Some("/m/Gone".as_ref())).is_empty());

        assert_eq!(
            parent_of(&t, "/m/Rock".as_ref()),
            None,
            "top-level folder: parent is the top level"
        );
        assert_eq!(parent_of(&t, "/m/Rock/Metal".as_ref()), Some("/m/Rock".into()));
        assert_eq!(parent_of(&t, "/m/Nope".as_ref()), None);
    }
}
