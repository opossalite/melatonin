//! A field that holds several values, shown as one row per value (docs/UI_FEEDBACK_2026-12-12.md 1.3).
//!
//! Two artists stored as two entries and one entry that contains "aldn; glaive" must look different, so the
//! editor never joins values into one text box. A row whose value contains one of the profile's split
//! separators gets a hint with a button that splits it into separate values.
//!
//! STATUS: done; the pure helpers are tested, the widget is checked by running the editor.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use melatonin_core::text::split_multi;

/// If `value` is one tag value that holds several names, the names; otherwise `None`.
pub fn split_hint(value: &str, separators: &[String]) -> Option<Vec<String>> {
    let parts = split_multi(value, separators);
    (parts.len() > 1).then_some(parts)
}

/// The values after splitting row `index` into its parts (other rows unchanged, empty rows dropped).
pub fn with_row_split(values: &[String], index: usize, separators: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, v) in values.iter().enumerate() {
        if i == index {
            out.extend(split_multi(v, separators));
        } else if !v.trim().is_empty() {
            out.push(v.trim().to_owned());
        }
    }
    out
}

/// The non-empty values of the rows, trimmed.
pub fn clean(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .collect()
}

type Callback = Rc<RefCell<Option<Box<dyn Fn(Vec<String>)>>>>;

#[derive(Clone)]
pub struct ValueList {
    root: gtk::Box,
    rows: gtk::Box,
    /// The text of each row, kept in step with the entries.
    texts: Rc<RefCell<Vec<String>>>,
    separators: Rc<RefCell<Vec<String>>>,
    placeholder: Rc<RefCell<String>>,
    /// True while the list is being set from outside: no change is reported.
    busy: Rc<Cell<bool>>,
    on_change: Callback,
}

impl ValueList {
    pub fn new(label: &str) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
        root.set_hexpand(true);
        root.set_valign(gtk::Align::Center);
        root.set_margin_top(6);
        root.set_margin_bottom(6);
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let add = gtk::Button::from_icon_name("list-add-symbolic");
        add.add_css_class("flat");
        add.set_halign(gtk::Align::Start);
        add.set_tooltip_text(Some("Add another value"));
        add.update_property(&[gtk::accessible::Property::Label(&format!("Add a value to {label}"))]);
        root.append(&rows);
        root.append(&add);
        let list = Self {
            root,
            rows,
            texts: Rc::new(RefCell::new(vec![String::new()])),
            separators: Rc::new(RefCell::new(Vec::new())),
            placeholder: Rc::new(RefCell::new(String::new())),
            busy: Rc::new(Cell::new(false)),
            on_change: Rc::new(RefCell::new(None)),
        };
        {
            let l = list.clone();
            add.connect_clicked(move |_| {
                l.texts.borrow_mut().push(String::new());
                l.rebuild(Some(l.texts.borrow().len() - 1));
            });
        }
        list.rebuild(None);
        list
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Called with the cleaned values whenever the user changes them.
    pub fn connect_changed(&self, f: impl Fn(Vec<String>) + 'static) {
        *self.on_change.borrow_mut() = Some(Box::new(f));
    }

    /// The separators that make a row show the "split" hint.
    pub fn set_separators(&self, seps: Vec<String>) {
        *self.separators.borrow_mut() = seps;
    }

    /// Show these values (no change is reported). An empty list shows one empty row.
    pub fn set_values(&self, values: &[String]) {
        self.busy.set(true);
        *self.texts.borrow_mut() = if values.is_empty() {
            vec![String::new()]
        } else {
            values.to_vec()
        };
        self.placeholder.borrow_mut().clear();
        self.rebuild(None);
        self.busy.set(false);
    }

    /// Several files hold different values: show an empty row with this placeholder.
    pub fn set_mixed(&self, placeholder: &str) {
        self.busy.set(true);
        *self.texts.borrow_mut() = vec![String::new()];
        *self.placeholder.borrow_mut() = placeholder.to_owned();
        self.rebuild(None);
        self.busy.set(false);
    }

    pub fn values(&self) -> Vec<String> {
        clean(&self.texts.borrow())
    }

    fn report(&self) {
        if self.busy.get() {
            return;
        }
        if let Some(f) = self.on_change.borrow().as_ref() {
            f(self.values());
        }
    }

    fn rebuild(&self, focus: Option<usize>) {
        while let Some(c) = self.rows.first_child() {
            self.rows.remove(&c);
        }
        let texts = self.texts.borrow().clone();
        let seps = self.separators.borrow().clone();
        for (i, text) in texts.iter().enumerate() {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let entry = gtk::Entry::new();
            entry.set_hexpand(true);
            entry.set_width_chars(30);
            entry.set_text(text);
            if texts.len() == 1 {
                entry.set_placeholder_text(Some(self.placeholder.borrow().as_str()));
            }
            {
                let l = self.clone();
                entry.connect_changed(move |e| {
                    if let Some(t) = l.texts.borrow_mut().get_mut(i) {
                        *t = e.text().to_string();
                    }
                    l.report();
                });
            }
            line.append(&entry);
            if texts.len() > 1 {
                let rm = gtk::Button::from_icon_name("list-remove-symbolic");
                rm.add_css_class("flat");
                rm.set_tooltip_text(Some("Remove this value"));
                let l = self.clone();
                rm.connect_clicked(move |_| {
                    l.texts.borrow_mut().remove(i);
                    l.rebuild(None);
                    l.report();
                });
                line.append(&rm);
            }
            row.append(&line);
            if let Some(parts) = split_hint(text, &seps) {
                let hint = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let sep = seps
                    .iter()
                    .find(|s| text.contains(s.as_str()))
                    .cloned()
                    .unwrap_or_default();
                let label = gtk::Label::new(Some(&format!(
                    "One tag value that contains “{}”. Shown as {} names.",
                    sep.replace(' ', "␣"),
                    parts.len()
                )));
                label.add_css_class("mel-dim");
                label.set_wrap(true);
                label.set_xalign(0.0);
                label.set_hexpand(true);
                let split = gtk::Button::with_label("Split into separate values");
                split.add_css_class("flat");
                let l = self.clone();
                split.connect_clicked(move |_| {
                    let seps = l.separators.borrow().clone();
                    let next = with_row_split(&l.texts.borrow(), i, &seps);
                    *l.texts.borrow_mut() = if next.is_empty() { vec![String::new()] } else { next };
                    l.rebuild(None);
                    l.report();
                });
                hint.append(&label);
                hint.append(&split);
                row.append(&hint);
            }
            self.rows.append(&row);
            if focus == Some(i) {
                entry.grab_focus();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn semi() -> Vec<String> {
        vec![";".into()]
    }

    #[test]
    fn a_value_with_a_separator_gets_a_split_hint() {
        assert_eq!(
            split_hint("aldn; glaive", &semi()),
            Some(vec!["aldn".to_string(), "glaive".to_string()])
        );
        assert_eq!(split_hint("aldn", &semi()), None);
        assert_eq!(
            split_hint("Simon & Garfunkel", &semi()),
            None,
            "only the configured separators"
        );
        assert_eq!(
            split_hint("aldn; glaive", &[]),
            None,
            "no separators: values stay as stored"
        );
    }

    #[test]
    fn splitting_one_row_keeps_the_others_and_stays_separate_without_a_silent_split() {
        let rows = vec![
            "aldn; glaive".to_string(),
            "Simon & Garfunkel".to_string(),
            "  ".to_string(),
        ];
        assert_eq!(
            with_row_split(&rows, 0, &semi()),
            ["aldn", "glaive", "Simon & Garfunkel"]
        );
        // Nothing splits a value the user did not ask to split.
        assert_eq!(clean(&rows), ["aldn; glaive", "Simon & Garfunkel"]);
    }
}
