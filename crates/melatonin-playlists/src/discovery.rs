//! Build the playlist tree from all roots. Directory structure = hierarchy.
//! Every root's top-level children are presented together (spec §7 "Presentation").

use std::path::{Path, PathBuf};

use melatonin_core::fs_safety::is_playlist_file;
use melatonin_core::text::sort_key;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    Managed,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistRoot {
    pub path: PathBuf,
    pub kind: RootKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Folder,
    Playlist,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistNode {
    /// Original path (file or directory).
    pub path: PathBuf,
    pub name: String,
    pub kind: NodeKind,
    pub root_kind: RootKind,
    /// Set when another node at the same level has the same name. The UI shows
    /// `location_hint` as a subtitle so identical names are never confused.
    pub duplicate_name: bool,
    pub location_hint: String,
    pub children: Vec<PlaylistNode>,
}

/// Maximum folder depth (guards against symlink loops).
const MAX_DEPTH: usize = 32;

pub fn discover(roots: &[PlaylistRoot]) -> Vec<PlaylistNode> {
    let mut top = Vec::new();
    for root in roots {
        if let Ok(meta) = std::fs::metadata(&root.path)
            && meta.is_dir()
        {
            top.extend(read_dir_nodes(&root.path, root, 0));
        }
    }
    finish_level(&mut top);
    top
}

fn read_dir_nodes(dir: &Path, root: &PlaylistRoot, depth: usize) -> Vec<PlaylistNode> {
    if depth > MAX_DEPTH {
        return vec![];
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let name_os = e.file_name();
        let Some(name) = name_os.to_str() else {
            tracing::warn!(path = %e.path().display(), "skipping non-UTF-8 playlist name");
            continue;
        };
        if name.starts_with('.') {
            continue; // hidden files and our own temp files
        }
        let path = e.path();
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.is_dir() {
            let mut children = read_dir_nodes(&path, root, depth + 1);
            finish_level(&mut children);
            out.push(PlaylistNode {
                name: name.to_string(),
                kind: NodeKind::Folder,
                root_kind: root.kind,
                duplicate_name: false,
                location_hint: hint(&path, root),
                children,
                path,
            });
        } else if meta.is_file() && is_playlist_file(&path) {
            out.push(PlaylistNode {
                name: Path::new(name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(name)
                    .to_string(),
                kind: NodeKind::Playlist,
                root_kind: root.kind,
                duplicate_name: false,
                location_hint: hint(&path, root),
                children: vec![],
                path,
            });
        }
    }
    out
}

fn hint(path: &Path, root: &PlaylistRoot) -> String {
    let parent = path.parent().unwrap_or(path);
    match root.kind {
        RootKind::Managed => parent
            .strip_prefix(&root.path)
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        RootKind::External => parent.display().to_string(),
    }
}

/// Folders first, then case-insensitive name, then path. Flag duplicate names.
fn finish_level(nodes: &mut [PlaylistNode]) {
    nodes.sort_by(|a, b| {
        (a.kind != NodeKind::Folder)
            .cmp(&(b.kind != NodeKind::Folder))
            .then_with(|| sort_key(&a.name).cmp(&sort_key(&b.name)))
            .then_with(|| a.path.cmp(&b.path))
    });
    for i in 0..nodes.len() {
        let dup = nodes
            .iter()
            .enumerate()
            .any(|(j, o)| j != i && o.kind == nodes[i].kind && sort_key(&o.name) == sort_key(&nodes[i].name));
        nodes[i].duplicate_name = dup;
    }
}

/// Find a node by path anywhere in the tree.
pub fn find<'a>(nodes: &'a [PlaylistNode], path: &Path) -> Option<&'a PlaylistNode> {
    for n in nodes {
        if n.path == path {
            return Some(n);
        }
        if path.starts_with(&n.path)
            && let Some(f) = find(&n.children, path)
        {
            return Some(f);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_roots_and_flags_duplicates() {
        let t = tempfile::tempdir().unwrap();
        let managed = t.path().join("managed");
        let ext = t.path().join("music/Playlists");
        std::fs::create_dir_all(managed.join("Rock")).unwrap();
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(managed.join("Favorites.m3u8"), "").unwrap();
        std::fs::write(managed.join("Rock/Classic.m3u8"), "").unwrap();
        std::fs::write(managed.join(".tmp.m3u8"), "").unwrap();
        std::fs::write(managed.join("notes.txt"), "").unwrap();
        std::fs::write(ext.join("favorites.m3u"), "").unwrap();
        let nodes = discover(&[
            PlaylistRoot {
                path: managed.clone(),
                kind: RootKind::Managed,
            },
            PlaylistRoot {
                path: ext.clone(),
                kind: RootKind::External,
            },
        ]);
        let names: Vec<_> = nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Rock", "Favorites", "favorites"]);
        assert!(nodes[1].duplicate_name && nodes[2].duplicate_name);
        assert_eq!(nodes[0].children[0].name, "Classic");
        assert!(find(&nodes, &managed.join("Rock/Classic.m3u8")).is_some());
    }

    #[test]
    fn missing_root_is_fine() {
        assert!(
            discover(&[PlaylistRoot {
                path: "/nonexistent/x".into(),
                kind: RootKind::External
            }])
            .is_empty()
        );
    }
}
