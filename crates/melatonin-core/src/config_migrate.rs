//! Renamed, moved and removed config keys (docs/UI_FEEDBACK_2026-12-13.md B1).
//!
//! One table of rules, applied in two places:
//! * [`crate::config::load`] migrates every layer **in memory**, so an old key in the user's own
//!   `~/.config/melatonin/config.toml` (which Melatonin never rewrites) keeps working and is reported in Advanced;
//! * [`migrate_override_file`] rewrites the **override file** once at startup (it is Melatonin's own file).
//!
//! Rules are idempotent. When the old and the new key are both present, the new one wins and the old one is dropped.
//! `toml_edit` keeps comments and ordering.
//!
//! STATUS: done and tested. Later items add their renames to [`RULES`].

use toml_edit::{DocumentMut, Item, Table};

use crate::config::ConfigError;
use crate::fs_safety::AppFs;
use crate::paths::AppPaths;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The value moves to `to`.
    Rename,
    /// A boolean moves to `to` with its meaning inverted (`exclude_hidden` becomes `show_hidden`).
    RenameInvertBool,
    /// The key no longer exists (its feature was removed); `to` is empty.
    Remove,
}

#[derive(Debug, Clone, Copy)]
pub struct Rule {
    pub from: &'static [&'static str],
    pub to: &'static [&'static str],
    pub kind: Kind,
}

pub const RULES: &[Rule] = &[
    // The spectrum's own section now holds its height.
    Rule {
        from: &["interface", "spectrum_height"],
        to: &["spectrum", "height"],
        kind: Kind::Rename,
    },
    Rule {
        from: &["library", "exclude_hidden"],
        to: &["library", "show_hidden"],
        kind: Kind::RenameInvertBool,
    },
    // Closing the window quits until the tray applet exists (L.3).
    Rule {
        from: &["interface", "close_to_background"],
        to: &[],
        kind: Kind::Remove,
    },
];

/// One migration that was applied, for the "Problems in your settings files" list in Advanced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub from: String,
    /// `None`: the key was removed.
    pub to: Option<String>,
}

fn dotted(path: &[&str]) -> String {
    path.join(".")
}

fn table_at<'a>(doc: &'a mut DocumentMut, path: &[&str]) -> Option<&'a mut Table> {
    let mut t = doc.as_table_mut();
    for part in path {
        t = t.get_mut(part)?.as_table_mut()?;
    }
    Some(t)
}

fn take(doc: &mut DocumentMut, path: &[&str]) -> Option<Item> {
    let (last, parents) = path.split_last()?;
    let item = table_at(doc, parents)?.remove(last)?;
    // Do not leave an empty `[section]` behind.
    if let Some((section, up)) = parents.split_last()
        && table_at(doc, parents).is_some_and(|t| t.is_empty())
        && let Some(parent) = table_at(doc, up)
    {
        parent.remove(section);
    }
    Some(item)
}

fn exists(doc: &mut DocumentMut, path: &[&str]) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return false;
    };
    table_at(doc, parents).is_some_and(|t| t.contains_key(last))
}

fn put(doc: &mut DocumentMut, path: &[&str], item: Item) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut t = doc.as_table_mut();
    for part in parents {
        let entry = t.entry(part).or_insert_with(|| Item::Table(Table::new()));
        match entry.as_table_mut() {
            Some(next) => t = next,
            None => return,
        }
    }
    t.insert(last, item);
}

/// The spectrum's gaps, spacing, pixel width and alignment became one bar width percentage (B3.3). Zero gap
/// (`gaps = false` or `gap_px = 0`) gives bars that touch, anything else the new default look.
const OLD_BAR_LAYOUT: [&str; 5] = ["gaps", "gap_px", "spacing_px", "bar_width_px", "align"];

fn migrate_bar_width(doc: &mut DocumentMut, applied: &mut Vec<Applied>) {
    let present: Vec<&str> = OLD_BAR_LAYOUT
        .into_iter()
        .filter(|k| exists(doc, &["spectrum", k]))
        .collect();
    if present.is_empty() {
        return;
    }
    let gaps = take(doc, &["spectrum", "gaps"])
        .and_then(|i| i.as_bool())
        .unwrap_or(true);
    let gap_px = take(doc, &["spectrum", "gap_px"])
        .and_then(|i| i.as_integer())
        .unwrap_or(1);
    for k in ["spacing_px", "bar_width_px", "align"] {
        take(doc, &["spectrum", k]);
    }
    let new = ["spectrum", "bar_width_percent"];
    if !exists(doc, &new) {
        put(doc, &new, toml_edit::value(if !gaps || gap_px == 0 { 100 } else { 80 }));
    }
    for k in present {
        applied.push(Applied {
            from: format!("spectrum.{k}"),
            to: matches!(k, "gaps" | "gap_px").then(|| dotted(&new)),
        });
    }
}

/// Apply every rule to `doc`. Returns what changed (empty when nothing was old).
pub fn migrate_doc(doc: &mut DocumentMut) -> Vec<Applied> {
    let mut applied = Vec::new();
    migrate_bar_width(doc, &mut applied);
    for rule in RULES {
        if !exists(doc, rule.from) {
            continue;
        }
        let Some(old) = take(doc, rule.from) else {
            continue;
        };
        match rule.kind {
            Kind::Remove => applied.push(Applied {
                from: dotted(rule.from),
                to: None,
            }),
            Kind::Rename | Kind::RenameInvertBool => {
                // The new key wins when both exist.
                if !exists(doc, rule.to) {
                    let item = match (rule.kind, old.as_bool()) {
                        (Kind::RenameInvertBool, Some(b)) => toml_edit::value(!b),
                        _ => old,
                    };
                    put(doc, rule.to, item);
                }
                applied.push(Applied {
                    from: dotted(rule.from),
                    to: Some(dotted(rule.to)),
                });
            }
        }
    }
    applied
}

/// Migrate `text` (a config file's content). Returns the new text and what changed; the text is untouched when
/// nothing was old, and a file that does not parse is returned as is (the loader reports it).
pub fn migrate_text(text: &str) -> (String, Vec<Applied>) {
    let Ok(mut doc) = text.parse::<DocumentMut>() else {
        return (text.to_owned(), vec![]);
    };
    let applied = migrate_doc(&mut doc);
    if applied.is_empty() {
        (text.to_owned(), applied)
    } else {
        (doc.to_string(), applied)
    }
}

/// Rewrite the override file once if it holds old keys. Missing file: nothing to do.
pub fn migrate_override_file(fs: &AppFs, paths: &AppPaths) -> Result<Vec<Applied>, ConfigError> {
    let file = paths.override_config_file();
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(source) => return Err(ConfigError::Read { path: file, source }),
    };
    let (new, applied) = migrate_text(&text);
    if !applied.is_empty() {
        fs.write_atomic(&file, new.as_bytes())?;
        tracing::info!(count = applied.len(), "migrated old keys in the override file");
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str) -> (String, Vec<Applied>) {
        migrate_text(text)
    }

    #[test]
    fn spectrum_height_moves_into_the_spectrum_section() {
        let (out, applied) = run("[interface]\ntheme = \"x\"\nspectrum_height = 160\n");
        let v: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(v["spectrum"]["height"].as_integer(), Some(160));
        assert!(v["interface"].as_table().unwrap().get("spectrum_height").is_none());
        assert_eq!(v["interface"]["theme"].as_str(), Some("x"));
        assert_eq!(
            applied,
            vec![Applied {
                from: "interface.spectrum_height".into(),
                to: Some("spectrum.height".into())
            }]
        );
    }

    #[test]
    fn exclude_hidden_becomes_show_hidden_inverted() {
        let (out, _) = run("[library]\nexclude_hidden = false\n");
        let v: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(v["library"]["show_hidden"].as_bool(), Some(true));
        assert!(v["library"].as_table().unwrap().get("exclude_hidden").is_none());
        let (out, _) = run("[library]\nexclude_hidden = true\n");
        let v: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(v["library"]["show_hidden"].as_bool(), Some(false));
    }

    #[test]
    fn a_removed_key_is_dropped_and_reported() {
        let (out, applied) = run("[interface]\nclose_to_background = false\n");
        assert!(!out.contains("close_to_background"));
        assert!(!out.contains("[interface]"), "empty section removed: {out:?}");
        assert_eq!(applied[0].to, None);
    }

    #[test]
    fn the_old_bar_layout_becomes_one_percentage() {
        // The user's own settings: gaps on, 4 px.
        let (out, applied) = run(
            "[spectrum]\ngaps = true\ngap_px = 4\nspacing_px = 0\nbar_width_px = 0\nalign = \"center\"\npeaks = true\n",
        );
        let v: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(v["spectrum"]["bar_width_percent"].as_integer(), Some(80));
        assert_eq!(
            v["spectrum"].as_table().unwrap().len(),
            2,
            "only peaks and the percentage remain: {out}"
        );
        assert_eq!(applied.len(), 5);
        let (out, _) = run("[spectrum]\ngaps = false\n");
        assert_eq!(
            toml::from_str::<toml::Table>(&out).unwrap()["spectrum"]["bar_width_percent"].as_integer(),
            Some(100)
        );
        let (out, _) = run("[spectrum]\ngap_px = 0\n");
        assert_eq!(
            toml::from_str::<toml::Table>(&out).unwrap()["spectrum"]["bar_width_percent"].as_integer(),
            Some(100)
        );
        // An existing new key is kept.
        let (out, _) = run("[spectrum]\ngaps = false\nbar_width_percent = 60\n");
        assert_eq!(
            toml::from_str::<toml::Table>(&out).unwrap()["spectrum"]["bar_width_percent"].as_integer(),
            Some(60)
        );
    }

    #[test]
    fn the_new_key_wins_when_both_exist() {
        let (out, applied) = run("[interface]\nspectrum_height = 160\n[spectrum]\nheight = 120\n");
        let v: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(v["spectrum"]["height"].as_integer(), Some(120));
        assert_eq!(applied.len(), 1);
    }

    #[test]
    fn migrating_twice_changes_nothing_and_comments_survive() {
        let text = "# mine\n[interface]\ntheme = \"x\"\nspectrum_height = 160 # tall\n";
        let (once, applied) = run(text);
        assert_eq!(applied.len(), 1);
        assert!(once.contains("# mine"));
        let (twice, applied2) = run(&once);
        assert_eq!(once, twice);
        assert!(applied2.is_empty());
    }

    #[test]
    fn text_without_old_keys_is_returned_verbatim() {
        let text = "[playback]\nreplaygain = \"off\"   # exactly like this\n";
        assert_eq!(run(text), (text.to_owned(), vec![]));
        // Not TOML: left alone, the loader reports it.
        assert_eq!(run("[[[").0, "[[[");
    }
}
