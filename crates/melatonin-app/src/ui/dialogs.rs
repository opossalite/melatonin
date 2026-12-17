//! Small modal dialogs shared by the pages: ask for a name, confirm an action, pick a playlist.

use std::path::PathBuf;

use adw::prelude::*;
use melatonin_playlists::discovery::{NodeKind, RootKind};
use melatonin_playlists::{PlaylistEntry, PlaylistNode};
use melatonin_service::PlaylistCommand;

use super::ctx::Ctx;

/// Ask for a line of text. `on_ok` gets the trimmed, non-empty answer.
pub fn ask_text(
    anchor: &impl IsA<gtk::Widget>,
    heading: &str,
    initial: &str,
    action: &str,
    on_ok: impl Fn(String) + 'static,
) {
    let dialog = adw::AlertDialog::new(Some(heading), None);
    let entry = gtk::Entry::new();
    entry.set_text(initial);
    entry.set_activates_default(true);
    dialog.set_extra_child(Some(&entry));
    dialog.add_responses(&[("cancel", "Cancel"), ("ok", action)]);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");
    // The action is off while the name is blank (it used to close and silently do nothing).
    dialog.set_response_enabled("ok", !initial.trim().is_empty());
    {
        let dialog = dialog.downgrade();
        entry.connect_changed(move |e| {
            if let Some(d) = dialog.upgrade() {
                d.set_response_enabled("ok", !e.text().trim().is_empty());
            }
        });
    }
    let field = entry.clone();
    dialog.connect_response(None, move |_, id| {
        let text = field.text().trim().to_string();
        if id == "ok" && !text.is_empty() {
            on_ok(text);
        }
    });
    dialog.present(Some(anchor));
    entry.grab_focus();
}

/// Ask before doing something that cannot be undone.
pub fn confirm(
    anchor: &impl IsA<gtk::Widget>,
    heading: &str,
    body: &str,
    action: &str,
    destructive: bool,
    on_ok: impl Fn() + 'static,
) {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.add_responses(&[("cancel", "Cancel"), ("ok", action)]);
    dialog.set_response_appearance(
        "ok",
        if destructive {
            adw::ResponseAppearance::Destructive
        } else {
            adw::ResponseAppearance::Suggested
        },
    );
    dialog.set_close_response("cancel");
    dialog.connect_response(Some("ok"), move |_, _| on_ok());
    dialog.present(Some(anchor));
}

/// Managed playlists (the ones Melatonin can add to in place), depth first, with a folder path
/// for display when names repeat.
pub fn managed_playlists(tree: &[PlaylistNode]) -> Vec<(PathBuf, String)> {
    fn walk(nodes: &[PlaylistNode], prefix: &str, out: &mut Vec<(PathBuf, String)>) {
        for n in nodes {
            match n.kind {
                NodeKind::Folder => walk(&n.children, &format!("{prefix}{} / ", n.name), out),
                NodeKind::Playlist if n.root_kind == RootKind::Managed => {
                    out.push((n.path.clone(), format!("{prefix}{}", n.name)))
                }
                NodeKind::Playlist => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(tree, "", &mut out);
    out
}

/// "Add to playlist": choose a managed playlist (or create one) and append `paths`.
pub fn pick_playlist(ctx: &Ctx, anchor: &impl IsA<gtk::Widget>, paths: Vec<PathBuf>) {
    let dialog = adw::AlertDialog::new(
        Some("Add to playlist"),
        Some(&match paths.len() {
            1 => "1 track".to_string(),
            n => format!("{n} tracks"),
        }),
    );
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    let playlists = managed_playlists(&ctx.tree.borrow());
    let new_row = adw::ActionRow::builder()
        .title("New playlist…")
        .activatable(true)
        .build();
    new_row.add_prefix(&gtk::Image::from_icon_name("list-add-symbolic"));
    list.append(&new_row);
    for (_, name) in &playlists {
        list.append(&adw::ActionRow::builder().title(name).activatable(true).build());
    }
    let scroller = gtk::ScrolledWindow::builder()
        .child(&list)
        .min_content_height(120)
        .max_content_height(360)
        .propagate_natural_height(true)
        .build();
    dialog.set_extra_child(Some(&scroller));
    dialog.add_response("cancel", "Cancel");
    dialog.set_close_response("cancel");
    {
        let (ctx, anchor, dialog, paths) = (
            ctx.clone(),
            anchor.clone().upcast::<gtk::Widget>(),
            dialog.clone(),
            paths,
        );
        list.connect_row_activated(move |_, row| {
            let i = row.index() as usize;
            if i == 0 {
                let (ctx, paths) = (ctx.clone(), paths.clone());
                dialog.close();
                ask_text(&anchor, "New playlist", "", "Create", move |name| {
                    ctx.handle.playlists(PlaylistCommand::Create {
                        folder: ctx.managed_dir(),
                        name,
                        entries: paths.iter().cloned().map(PlaylistEntry::from_path).collect(),
                    });
                });
            } else if let Some((original, _)) = playlists.get(i - 1) {
                ctx.handle.playlists(PlaylistCommand::Append {
                    original: original.clone(),
                    paths: paths.clone(),
                });
                dialog.close();
            }
        });
    }
    dialog.present(Some(anchor));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, kind: NodeKind, root: RootKind, children: Vec<PlaylistNode>) -> PlaylistNode {
        PlaylistNode {
            path: format!("/{name}").into(),
            name: name.into(),
            kind,
            root_kind: root,
            duplicate_name: false,
            location_hint: String::new(),
            children,
        }
    }

    #[test]
    fn only_managed_playlists_are_offered_with_their_folder() {
        let tree = vec![
            node(
                "Rock",
                NodeKind::Folder,
                RootKind::Managed,
                vec![node("Classic", NodeKind::Playlist, RootKind::Managed, vec![])],
            ),
            node("Favorites", NodeKind::Playlist, RootKind::Managed, vec![]),
            node("FromDisk", NodeKind::Playlist, RootKind::External, vec![]),
        ];
        let names: Vec<String> = managed_playlists(&tree).into_iter().map(|(_, n)| n).collect();
        assert_eq!(names, ["Rock / Classic", "Favorites"]);
    }
}
