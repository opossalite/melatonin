//! Dropdowns whose text is never cut off (docs/UI_FEEDBACK_2026-12-13.md B2.3).
//!
//! The default combo row ends long option texts in "…" both in the row and in its popup, where hovering does not
//! help. Here the popup's options wrap onto more lines, and a combo row shows its choice as the (wrapping) subtitle.

use adw::prelude::*;

/// Wrapping option labels for a popup list (`GtkStringList` items).
fn wrapping_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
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
        item.bind_property("selected", &check, "opacity")
            .transform_to(|_, selected: bool| Some(if selected { 1.0f64 } else { 0.0 }))
            .sync_create()
            .build();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.append(&label);
        row.append(&check);
        item.set_child(Some(&row));
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        if let (Some(label), Some(text)) = (
            item.child().and_then(|c| c.first_child()).and_downcast::<gtk::Label>(),
            item.item().and_downcast::<gtk::StringObject>(),
        ) {
            label.set_text(&text.string());
        }
    });
    factory
}

/// Option texts wrap at about this many characters in the popup.
const MAX_OPTION_CHARS: i32 = 44;

/// A combo row (built from strings) that never cuts its texts off.
pub fn combo_row(row: &adw::ComboRow) {
    // The choice goes into the subtitle line, which wraps, unless the row already explains itself there.
    // `use-subtitle` reads the text through `expression`: without one the subtitle stays empty and the row
    // shows no choice at all.
    if row.expression().is_none() {
        row.set_expression(Some(gtk::PropertyExpression::new(
            gtk::StringObject::static_type(),
            None::<gtk::Expression>,
            "string",
        )));
    }
    row.set_use_subtitle(row.subtitle().is_none_or(|s| s.is_empty()));
    row.set_list_factory(Some(&wrapping_factory()));
}

/// A dropdown (built from strings) whose popup never cuts its texts off.
pub fn dropdown(dd: &gtk::DropDown) {
    dd.set_list_factory(Some(&wrapping_factory()));
}
