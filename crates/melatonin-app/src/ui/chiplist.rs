//! An editable list of short strings, shown as chips (docs/UI_FEEDBACK_2026-12-12.md 1.6).
//!
//! Used by the profile editor for separators, field names and file patterns. Spaces are shown as `␣`, so
//! `"; "` and `";"` look different. Every change calls `on_change` with the new list.
//!
//! STATUS: done; the pure helpers are tested, the widget is checked by running the settings.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;

/// How an item is shown on a chip: spaces become `␣`, an empty item is `∅`.
pub fn shown(item: &str) -> String {
    if item.is_empty() {
        "∅".into()
    } else {
        item.replace(' ', "␣")
    }
}

/// The text a user types as an item: `␣` stands for a space (so `;␣` is `"; "`).
pub fn typed(text: &str) -> String {
    text.replace('␣', " ")
}

/// `items` with `item` added at the end; `None` if it is empty or already there.
pub fn added(items: &[String], item: &str) -> Option<Vec<String>> {
    if item.is_empty() || items.iter().any(|i| i == item) {
        return None;
    }
    let mut out = items.to_vec();
    out.push(item.to_owned());
    Some(out)
}

/// `items` with the one at `index` moved by `delta` places (clamped); `None` if nothing moves.
pub fn moved(items: &[String], index: usize, delta: isize) -> Option<Vec<String>> {
    let to = index.checked_add_signed(delta).filter(|t| *t < items.len())?;
    let mut out = items.to_vec();
    out.swap(index, to);
    Some(out)
}

/// The chips' own redraw function, reachable from the buttons on the chips.
type Redraw = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// A preferences row with a title, a description and the chips. `reorderable` adds ‹ › buttons to each chip.
pub fn row(
    title: &str,
    subtitle: &str,
    items: &[String],
    reorderable: bool,
    on_change: impl Fn(Vec<String>) + 'static,
) -> adw::PreferencesRow {
    row_with_setter(title, subtitle, items, reorderable, on_change).0
}

/// Shows a new list in a chip row without calling its `on_change` (for a change made elsewhere on the page).
pub type SetItems = Rc<dyn Fn(Vec<String>)>;

/// Like [`row`], plus a function that shows a list changed elsewhere, so the row's next change starts from it.
pub fn row_with_setter(
    title: &str,
    subtitle: &str,
    items: &[String],
    reorderable: bool,
    on_change: impl Fn(Vec<String>) + 'static,
) -> (adw::PreferencesRow, SetItems) {
    let current = Rc::new(RefCell::new(items.to_vec()));
    let on_change: Rc<dyn Fn(Vec<String>)> = Rc::new(on_change);
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 6);
    outer.set_margin_top(10);
    outer.set_margin_bottom(10);
    outer.set_margin_start(12);
    outer.set_margin_end(12);
    let heading = gtk::Label::new(Some(title));
    heading.set_xalign(0.0);
    heading.add_css_class("heading");
    outer.append(&heading);
    if !subtitle.is_empty() {
        let sub = gtk::Label::new(Some(subtitle));
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        sub.add_css_class("mel-dim");
        outer.append(&sub);
    }
    let flow = gtk::FlowBox::new();
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.add_css_class("mel-chips");
    flow.set_max_children_per_line(8);
    flow.set_homogeneous(false);
    outer.append(&flow);
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some("Add… (␣ is a space)"));
    let add = gtk::Button::with_label("Add");
    let adder = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    adder.append(&entry);
    adder.append(&add);
    outer.append(&adder);

    let render: Redraw = Rc::default();
    let draw: Rc<dyn Fn()> = {
        let (flow, current, on_change, render) = (flow.clone(), current.clone(), on_change.clone(), render.clone());
        Rc::new(move || {
            while let Some(c) = flow.first_child() {
                flow.remove(&c);
            }
            let items = current.borrow().clone();
            for (i, item) in items.iter().enumerate() {
                let chip = gtk::Box::new(gtk::Orientation::Horizontal, 2);
                chip.add_css_class("card");
                let apply = {
                    let (current, on_change, render) = (current.clone(), on_change.clone(), render.clone());
                    move |next: Vec<String>| {
                        *current.borrow_mut() = next.clone();
                        on_change(next);
                        if let Some(r) = render.borrow().as_ref() {
                            r();
                        }
                    }
                };
                let apply = Rc::new(apply);
                if reorderable && i > 0 {
                    let left = gtk::Button::from_icon_name("go-previous-symbolic");
                    left.add_css_class("flat");
                    left.set_tooltip_text(Some("Move earlier"));
                    let (apply, items) = (apply.clone(), items.clone());
                    left.connect_clicked(move |_| {
                        if let Some(n) = moved(&items, i, -1) {
                            apply(n);
                        }
                    });
                    chip.append(&left);
                }
                let label = gtk::Label::new(Some(&shown(item)));
                label.set_margin_start(8);
                label.set_margin_end(4);
                chip.append(&label);
                if reorderable && i + 1 < items.len() {
                    let right = gtk::Button::from_icon_name("go-next-symbolic");
                    right.add_css_class("flat");
                    right.set_tooltip_text(Some("Move later"));
                    let (apply, items) = (apply.clone(), items.clone());
                    right.connect_clicked(move |_| {
                        if let Some(n) = moved(&items, i, 1) {
                            apply(n);
                        }
                    });
                    chip.append(&right);
                }
                let rm = gtk::Button::from_icon_name("window-close-symbolic");
                rm.add_css_class("flat");
                rm.set_tooltip_text(Some("Remove"));
                rm.update_property(&[gtk::accessible::Property::Label(&format!("Remove {}", shown(item)))]);
                {
                    let (apply, items) = (apply.clone(), items.clone());
                    rm.connect_clicked(move |_| {
                        let mut n = items.clone();
                        n.remove(i);
                        apply(n);
                    });
                }
                chip.append(&rm);
                flow.append(&chip);
            }
            if items.is_empty() {
                let none = gtk::Label::new(Some("None"));
                none.add_css_class("mel-dim");
                flow.append(&none);
            }
        })
    };
    *render.borrow_mut() = Some(draw.clone());
    draw();

    let do_add: Rc<dyn Fn()> = {
        let (entry, current, on_change, draw) = (entry.clone(), current.clone(), on_change.clone(), draw.clone());
        Rc::new(move || {
            let item = typed(entry.text().as_str());
            if let Some(next) = added(&current.borrow(), &item) {
                *current.borrow_mut() = next.clone();
                on_change(next);
                entry.set_text("");
                draw();
            }
        })
    };
    {
        let do_add = do_add.clone();
        add.connect_clicked(move |_| do_add());
    }
    entry.connect_activate(move |_| do_add());

    let prefs_row = adw::PreferencesRow::new();
    prefs_row.set_activatable(false);
    prefs_row.set_child(Some(&outer));
    let set: SetItems = Rc::new(move |items| {
        *current.borrow_mut() = items;
        draw();
    });
    (prefs_row, set)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn spaces_are_visible_and_typeable() {
        assert_eq!(shown("; "), ";␣");
        assert_eq!(shown(" / "), "␣/␣");
        assert_eq!(shown(""), "∅");
        assert_eq!(typed(";␣"), "; ");
        assert_ne!(shown(";"), shown("; "), "the two separators look different");
    }

    #[test]
    fn adding_skips_empty_and_duplicate_items() {
        assert_eq!(added(&v(&[";"]), " & "), Some(v(&[";", " & "])));
        assert_eq!(added(&v(&[";"]), ";"), None);
        assert_eq!(added(&v(&[";"]), ""), None);
    }

    #[test]
    fn moving_stays_inside_the_list() {
        let l = v(&["a", "b", "c"]);
        assert_eq!(moved(&l, 1, -1), Some(v(&["b", "a", "c"])));
        assert_eq!(moved(&l, 1, 1), Some(v(&["a", "c", "b"])));
        assert_eq!(moved(&l, 0, -1), None);
        assert_eq!(moved(&l, 2, 1), None);
    }
}
