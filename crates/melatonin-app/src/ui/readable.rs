//! Dropdowns whose text is never cut off (docs/UI_FEEDBACK_2026-12-13.md B2.3).
//!
//! The default combo row ends long option texts in "…" both in the row and in its popup, where hovering does not
//! help. Here the popup's options wrap onto more lines, and a combo row shows its choice as the (wrapping) subtitle.

use adw::prelude::*;
use gtk::glib;

/// Wrapping option labels for a popup list (`GtkStringList` items). `owner` is the dropdown or combo row: its
/// `selected` index decides which option has the check mark. (The list item's own "selected" flag is never set in
/// these popups, so the check mark used to be missing everywhere.)
fn wrapping_factory(owner: &impl IsA<glib::Object>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let owner = owner.upcast_ref::<glib::Object>().downgrade();
    let owner_for_bind = owner.clone();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_max_width_chars(MAX_OPTION_CHARS);
        label.set_margin_top(4);
        label.set_margin_bottom(4);
        // The chosen option gets a check mark, like the default popup (replacing the factory drops it).
        let check = gtk::Image::from_icon_name("object-select-symbolic");
        check.set_opacity(0.0);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.append(&label);
        row.append(&check);
        item.set_child(Some(&row));
        // Follow the owner's choice while this row exists.
        if let Some(o) = owner.upgrade() {
            let (item, check) = (item.downgrade(), check.downgrade());
            o.connect_notify_local(Some("selected"), move |o, _| {
                if let (Some(item), Some(check)) = (item.upgrade(), check.upgrade()) {
                    mark(&check, &item, o);
                }
            });
        }
    });
    let owner = owner_for_bind;
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = item.child();
        if let (Some(label), Some(text)) = (
            row.as_ref().and_then(|c| c.first_child()).and_downcast::<gtk::Label>(),
            item.item().and_downcast::<gtk::StringObject>(),
        ) {
            label.set_text(&text.string());
        }
        if let (Some(check), Some(o)) = (
            row.as_ref().and_then(|c| c.last_child()).and_downcast::<gtk::Image>(),
            owner.upgrade(),
        ) {
            mark(&check, item, &o);
        }
    });
    factory
}

/// Show the check mark when this row is the owner's selected option.
fn mark(check: &gtk::Image, item: &gtk::ListItem, owner: &glib::Object) {
    let selected = owner.property::<u32>("selected");
    check.set_opacity(if item.position() == selected { 1.0 } else { 0.0 });
}

/// Option texts wrap at about this many characters in the popup.
const MAX_OPTION_CHARS: i32 = 44;

/// A combo row (built from strings) that never cuts its texts off. Without a subtitle of its own, the choice is
/// written into the subtitle line (which wraps) and the row's right side stays empty; otherwise the choice shows
/// on the right as usual. Set by hand: `use-subtitle` left the subtitle empty (the Theme row showed no theme).
pub fn combo_row(row: &adw::ComboRow) {
    if row.expression().is_none() {
        row.set_expression(Some(gtk::PropertyExpression::new(
            gtk::StringObject::static_type(),
            None::<gtk::Expression>,
            "string",
        )));
    }
    row.set_list_factory(Some(&wrapping_factory(row)));
    if row.subtitle().is_none_or(|s| s.is_empty()) {
        row.set_factory(Some(&gtk::SignalListItemFactory::new()));
        let show = |r: &adw::ComboRow| {
            let text = r
                .selected_item()
                .and_downcast::<gtk::StringObject>()
                .map(|s| s.string().to_string())
                .unwrap_or_default();
            r.set_subtitle(&text);
        };
        show(row);
        row.connect_selected_item_notify(show);
    }
}

/// A dropdown (built from strings) whose popup never cuts its texts off.
pub fn dropdown(dd: &gtk::DropDown) {
    dd.set_list_factory(Some(&wrapping_factory(dd)));
}
