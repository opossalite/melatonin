//! The spectrum's settings window (docs/UI_FEEDBACK_2026-12-13.md B3.6): three columns of every spectrum option.
//!
//! Every change is written to the overrides file at once, so the spectrum behind the window shows it (live
//! preview). "Cancel" writes the settings back as they were when the window opened; "OK" keeps them.

use adw::prelude::*;
use melatonin_core::config::{SpectrumColorScheme, SpectrumConfig};
use melatonin_core::theme::Color;

use super::ctx::Ctx;

const KEY: &str = "spectrum";

/// Open the window over `anchor`.
pub fn open(ctx: &Ctx, anchor: &impl IsA<gtk::Widget>) {
    let before = ctx.state.borrow().config.spectrum.clone();
    let dialog = adw::Dialog::builder()
        .title("Spectrum settings")
        .content_width(900)
        .follows_content_size(false)
        .build();

    let columns = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    columns.set_margin_top(12);
    columns.set_margin_bottom(12);
    columns.set_margin_start(18);
    columns.set_margin_end(18);
    columns.set_homogeneous(true);
    columns.append(&bars_column(ctx, &before));
    columns.append(&background_column(ctx, &before));
    columns.append(&colors_column(ctx, &before));

    let scroll = gtk::ScrolledWindow::builder()
        .child(&columns)
        .propagate_natural_height(true)
        .max_content_height(640)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();

    let cancel = gtk::Button::with_label("Cancel");
    let ok = gtk::Button::with_label("OK");
    ok.add_css_class("suggested-action");
    let bar = adw::HeaderBar::new();
    bar.set_show_end_title_buttons(false);
    bar.set_show_start_title_buttons(false);
    bar.pack_start(&cancel);
    bar.pack_end(&ok);

    let view = adw::ToolbarView::new();
    view.add_top_bar(&bar);
    view.set_content(Some(&scroll));
    dialog.set_child(Some(&view));
    dialog.set_default_widget(Some(&ok));

    // OK keeps what the preview showed; Cancel (and Escape, and closing) writes the old settings back.
    let keep = std::rc::Rc::new(std::cell::Cell::new(false));
    {
        let (d, keep) = (dialog.clone(), keep.clone());
        ok.connect_clicked(move |_| {
            keep.set(true);
            d.close();
        });
        let d = dialog.clone();
        cancel.connect_clicked(move |_| {
            d.close();
        });
    }
    {
        let ctx = ctx.clone();
        dialog.connect_closed(move |_| {
            if !keep.get() {
                restore(&ctx, &before);
            }
        });
    }
    dialog.present(Some(anchor));
}

/// Write every spectrum setting back to the values in `before`.
fn restore(ctx: &Ctx, before: &SpectrumConfig) {
    let Ok(text) = toml::to_string(&toml::Table::from_iter([(
        KEY.to_string(),
        toml::Value::try_from(before).unwrap_or(toml::Value::Table(Default::default())),
    )])) else {
        return;
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return;
    };
    let Some(table) = doc.get(KEY).and_then(|i| i.as_table()) else {
        return;
    };
    for (key, item) in table.iter() {
        if let Some(sub) = item.as_table() {
            for (k, v) in sub.iter() {
                ctx.set_config_item(&[KEY, key, k], v.clone());
            }
        } else {
            ctx.set_config_item(&[KEY, key], item.clone());
        }
    }
}

fn column(title: &str) -> (gtk::Box, adw::PreferencesGroup) {
    let col = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let group = adw::PreferencesGroup::builder().title(title).build();
    col.append(&group);
    (col, group)
}

fn switch(ctx: &Ctx, group: &adw::PreferencesGroup, title: &str, key: &'static str, on: bool) {
    let row = adw::SwitchRow::builder().title(title).active(on).build();
    let ctx = ctx.clone();
    row.connect_active_notify(move |r| ctx.set_config_bool(&[KEY, key], r.is_active()));
    group.add(&row);
}

fn spin(
    ctx: &Ctx,
    group: &adw::PreferencesGroup,
    title: &str,
    key: &'static str,
    v: u32,
    range: (u32, u32),
    step: u32,
) {
    let row = adw::SpinRow::with_range(f64::from(range.0), f64::from(range.1), f64::from(step));
    row.set_title(title);
    row.set_value(f64::from(v));
    let ctx = ctx.clone();
    row.connect_value_notify(move |r| ctx.set_config_item(&[KEY, key], toml_edit::value(r.value() as i64)));
    group.add(&row);
}

/// A choice between texts, stored under `key` as the matching entry of `values`.
fn choice(
    ctx: &Ctx,
    group: &adw::PreferencesGroup,
    title: &str,
    key: &'static str,
    options: &[(&'static str, &str)],
    current: &str,
) -> adw::ComboRow {
    let labels: Vec<&str> = options.iter().map(|o| o.1).collect();
    let row = adw::ComboRow::builder()
        .title(title)
        .model(&gtk::StringList::new(&labels))
        .selected(options.iter().position(|o| o.0 == current).unwrap_or(0) as u32)
        .build();
    super::readable::combo_row(&row);
    let values: Vec<&'static str> = options.iter().map(|o| o.0).collect();
    let ctx = ctx.clone();
    row.connect_selected_notify(move |r| {
        if let Some(v) = values.get(r.selected() as usize) {
            ctx.set_config_item(&[KEY, key], toml_edit::value(*v));
        }
    });
    group.add(&row);
    row
}

fn bars_column(ctx: &Ctx, c: &SpectrumConfig) -> gtk::Box {
    use melatonin_core::config::{SpectrumDraw, SpectrumStyle};
    let (col, g) = column("Bars");
    choice(
        ctx,
        &g,
        "Style",
        "style",
        &[("musical", "One bar per note"), ("solid", "Continuous curve")],
        if c.style == SpectrumStyle::Musical {
            "musical"
        } else {
            "solid"
        },
    );
    choice(
        ctx,
        &g,
        "Drawing",
        "draw",
        &[("fill", "Filled"), ("outline", "Outline"), ("led", "LED lines")],
        match c.draw {
            SpectrumDraw::Fill => "fill",
            SpectrumDraw::Outline => "outline",
            SpectrumDraw::Led => "led",
        },
    );
    spin(
        ctx,
        &g,
        "Bar width (%)",
        "bar_width_percent",
        c.bar_width_percent,
        (1, 100),
        5,
    );
    spin(ctx, &g, "Height (px)", "height", c.height, (32, 400), 8);
    switch(ctx, &g, "Smooth the bass (interpolation)", "interpolate", c.interpolate);
    switch(ctx, &g, "Peak markers", "peaks", c.peaks);
    switch(ctx, &g, "Peaks in the peak color", "peak_color", c.peak_color);
    switch(ctx, &g, "Bars fall slowly", "bar_gravity", c.bar_gravity);
    col
}

fn background_column(ctx: &Ctx, c: &SpectrumConfig) -> gtk::Box {
    let (col, g) = column("Background and labels");
    switch(ctx, &g, "Lines every 10 dB", "grid", c.grid);
    switch(ctx, &g, "Level labels on the left", "labels_left", c.labels_left);
    switch(ctx, &g, "Level labels on the right", "labels_right", c.labels_right);
    switch(ctx, &g, "Shade white keys", "white_keys", c.white_keys);
    switch(ctx, &g, "Shade black keys", "black_keys", c.black_keys);
    switch(ctx, &g, "Line at every C", "octave_grid", c.octave_grid);
    switch(ctx, &g, "Note names", "note_labels", c.note_labels);
    switch(ctx, &g, "Show the note under the pointer", "hover", c.hover);
    switch(
        ctx,
        &g,
        "Octave lines under the pointer",
        "hover_octaves",
        c.hover_octaves,
    );
    col
}

fn rgba(c: Color) -> gtk::gdk::RGBA {
    let (r, g, b, a) = c.to_f64();
    gtk::gdk::RGBA::new(r as f32, g as f32, b as f32, a as f32)
}

/// "#rrggbb" (or "#rrggbbaa" when translucent) for a picked color.
fn hex(c: &gtk::gdk::RGBA) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b, a) = (byte(c.red()), byte(c.green()), byte(c.blue()), byte(c.alpha()));
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

fn color_button(title: &str) -> gtk::ColorDialogButton {
    let dialog = gtk::ColorDialog::new();
    dialog.set_title(title);
    dialog.set_with_alpha(true);
    let b = gtk::ColorDialogButton::new(Some(dialog));
    b.set_valign(gtk::Align::Center);
    b
}

fn colors_column(ctx: &Ctx, c: &SpectrumConfig) -> gtk::Box {
    let (col, g) = column("Colors");
    let scheme = choice(
        ctx,
        &g,
        "Colors",
        "colors",
        &[
            ("theme", "Use Melatonin theme colors"),
            ("classic", "Classic (original plugin)"),
            ("custom", "Custom colors"),
        ],
        match c.colors {
            SpectrumColorScheme::Theme => "theme",
            SpectrumColorScheme::Classic => "classic",
            SpectrumColorScheme::Custom => "custom",
        },
    );

    let custom = adw::PreferencesGroup::builder()
        .title("Custom colors")
        .description("Used when “Custom colors” is chosen.")
        .build();
    custom.set_sensitive(c.colors == SpectrumColorScheme::Custom);
    {
        let custom = custom.clone();
        scheme.connect_selected_notify(move |r| custom.set_sensitive(r.selected() == 2));
    }
    let single = |title: &str, key: &'static str, value: Color| {
        let row = adw::ActionRow::builder().title(title).build();
        let b = color_button(title);
        b.set_rgba(&rgba(value));
        let ctx = ctx.clone();
        b.connect_rgba_notify(move |b| {
            ctx.set_config_item(&[KEY, "custom_colors", key], toml_edit::value(hex(&b.rgba())))
        });
        row.add_suffix(&b);
        custom.add(&row);
    };
    single("Background", "background", c.custom_colors.background);
    single("Peak markers", "peak", c.custom_colors.peak);
    single("Lines", "grid", c.custom_colors.grid);
    single("Labels", "labels", c.custom_colors.labels);

    // The gradient: a row of buttons, bottom to top, written as one list.
    let stops: Vec<gtk::ColorDialogButton> = c
        .custom_colors
        .gradient
        .iter()
        .map(|c| {
            let b = color_button("Gradient color");
            b.set_rgba(&rgba(*c));
            b
        })
        .collect();
    let row = adw::ActionRow::builder()
        .title("Bars, bottom to top")
        .subtitle("Add or remove stops in the config file.")
        .build();
    let strip = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    strip.set_valign(gtk::Align::Center);
    for b in &stops {
        strip.append(b);
    }
    row.add_suffix(&strip);
    custom.add(&row);
    for b in &stops {
        let (ctx, stops) = (ctx.clone(), stops.clone());
        b.connect_rgba_notify(move |_| {
            let mut array = toml_edit::Array::new();
            for s in &stops {
                array.push(hex(&s.rgba()));
            }
            ctx.set_config_item(&[KEY, "custom_colors", "gradient"], toml_edit::value(array));
        });
    }
    col.append(&custom);
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picked_colors_round_trip_through_the_config_spelling() {
        for s in ["#002064", "#ffffff", "#12345680"] {
            assert_eq!(hex(&rgba(Color::parse(s).unwrap())), s);
        }
    }
}
