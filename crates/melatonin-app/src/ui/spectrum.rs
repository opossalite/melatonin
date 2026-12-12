//! Musical spectrum widget (spec §11): a DrawingArea that, on every frame-clock tick
//! (throttled to `spectrum.refresh_ms`), takes the sample window ending at the audible
//! running time from the SpectrumTap, runs the analyzer and redraws with theme colors.
//!
//! Resource use: no work while hidden. When there is no audio, the bars decay and the
//! widget stops redrawing after `silence_timeout_ms`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use melatonin_audio::spectrum::SpectrumAnalyzer;
use melatonin_core::config::{SpectrumAlign, SpectrumDraw, SpectrumStyle};
use melatonin_service::ServiceHandle;

use super::Shared;
use super::ctx::Ctx;

#[derive(Clone)]
pub struct Spectrum {
    area: gtk::DrawingArea,
    inner: std::rc::Weak<RefCell<Inner>>,
    actions: gtk::gio::SimpleActionGroup,
}

struct Inner {
    analyzer: Option<SpectrumAnalyzer>,
    last_update: Instant,
    /// Time banked towards the next analysis tick (a 60 Hz frame clock never hits 25 ms exactly).
    banked: Duration,
    last_audio: Instant,
    /// The pointer position over the widget, while it is over it.
    pointer: Option<(f64, f64)>,
    /// The grid, key columns and note names, drawn once for a size and settings (see `draw_static_cached`).
    static_layer: Option<(String, gtk::cairo::ImageSurface)>,
}

impl Spectrum {
    pub fn new(ctx: &Ctx, state: Shared, handle: ServiceHandle) -> Self {
        let height = state.borrow().config.interface.spectrum_height as i32;
        let area = gtk::DrawingArea::builder().content_height(height).hexpand(true).build();
        area.add_css_class("mel-spectrum");
        area.set_visible(state.borrow().config.interface.show_spectrum);
        area.update_property(&[gtk::accessible::Property::Label("Musical spectrum")]);
        let actions = install_menu(ctx, &area, &state);
        let inner = Rc::new(RefCell::new(Inner {
            analyzer: None,
            last_update: Instant::now(),
            banked: Duration::ZERO,
            last_audio: Instant::now(),
            pointer: None,
            static_layer: None,
        }));
        {
            // Track the pointer for the frequency / note / level readout.
            let motion = gtk::EventControllerMotion::new();
            let (i1, i2) = (inner.clone(), inner.clone());
            let (a1, a2) = (area.clone(), area.clone());
            motion.connect_motion(move |_, x, y| {
                i1.borrow_mut().pointer = Some((x, y));
                a1.queue_draw();
            });
            motion.connect_leave(move |_| {
                i2.borrow_mut().pointer = None;
                a2.queue_draw();
            });
            area.add_controller(motion);
        }

        {
            let (inner, state) = (inner.clone(), state.clone());
            area.add_tick_callback(move |area, _clock| {
                let cfg = state.borrow().config.spectrum.clone();
                let mut g = inner.borrow_mut();
                let refresh = Duration::from_millis(cfg.refresh_ms.max(1) as u64);
                let now = Instant::now();
                let step = now - g.last_update;
                g.last_update = now;
                g.banked = (g.banked + step).min(refresh * 2);
                if g.banked < refresh {
                    return gtk::glib::ControlFlow::Continue;
                }
                g.banked -= refresh;
                let window = handle
                    .clock
                    .audible_running_time()
                    .and_then(|t| handle.spectrum_tap.window(t, cfg.fft_size as usize));
                match window {
                    Some(w) => {
                        let needs_new = g.analyzer.as_ref().is_none_or(|a| a.sample_rate() != w.rate);
                        if needs_new {
                            g.analyzer = Some(SpectrumAnalyzer::new(&cfg, w.rate, area.width().max(1) as usize));
                        }
                        let chans: Vec<&[f32]> = w.channels.iter().map(Vec::as_slice).collect();
                        if let Some(a) = g.analyzer.as_mut() {
                            a.process(&chans);
                        }
                        g.last_audio = Instant::now();
                        area.queue_draw();
                    }
                    None => {
                        let silent_for = g.last_audio.elapsed();
                        if let Some(a) = g.analyzer.as_mut()
                            && !a.is_silent()
                        {
                            a.decay();
                            area.queue_draw();
                        } else if silent_for > Duration::from_millis(cfg.silence_timeout_ms as u64) {
                            // Idle: nothing to draw. The callback stays cheap (one tap lookup).
                        }
                    }
                }
                gtk::glib::ControlFlow::Continue
            });
        }

        {
            let inner = inner.clone();
            area.set_draw_func(move |area, cr, w, h| {
                let (theme, cfg) = {
                    let st = state.borrow();
                    (st.theme.clone(), st.config.spectrum.clone())
                };
                // The theme's colors, or the original plugin's (right-click menu).
                let colors = melatonin_core::theme::spectrum_colors(&theme.spectrum, cfg.colors);
                let mut st = inner.borrow_mut();
                let bands = st.analyzer.as_ref().map_or_else(
                    || (cfg.note_max.clamp(0, 143) - cfg.note_min.clamp(0, 143) + 1).max(1) as usize,
                    SpectrumAnalyzer::band_count,
                );
                let frame = Frame::new(&cfg, f64::from(w), f64::from(h), bands);
                let (r, g, b, a) = colors.background.to_f64();
                cr.set_source_rgba(r, g, b, a);
                let _ = cr.paint();
                draw_static_cached(&mut st.static_layer, area.scale_factor(), cr, &frame, &cfg, &colors);
                let Some(an) = st.analyzer.as_ref() else { return };
                draw_bars(cr, &frame, &cfg, &colors, an);
                if cfg.hover
                    && let Some((px, py)) = st.pointer
                {
                    draw_hover(cr, &frame, &cfg, &colors, an, px, py);
                }
            });
        }

        // Rebuild the analyzer on resize (solid style depends on the width).
        let inner2 = inner.clone();
        area.connect_resize(move |_, _, _| inner2.borrow_mut().analyzer = None);

        Self {
            area,
            inner: Rc::downgrade(&inner),
            actions,
        }
    }

    /// Re-read the settings that were only applied once at construction.
    pub fn apply_config(&self, state: &Shared) {
        let i = &state.borrow().config.interface;
        self.area.set_visible(i.show_spectrum);
        self.area.set_content_height(i.spectrum_height as i32);
        sync_menu_state(&self.actions, &state.borrow().config);
        // Spectrum settings (gravity, ranges, FFT size...) are baked into the analyzer: rebuild it.
        if let Some(inner) = self.inner.upgrade() {
            inner.borrow_mut().analyzer = None;
        }
    }

    pub fn widget(&self) -> &gtk::DrawingArea {
        &self.area
    }
}

/// Height of the strip under the bars that holds the note names.
const LABEL_STRIP: f64 = 14.0;

/// The geometry of one frame: the widget's size, the part the bars use, and their horizontal layout.
struct Frame {
    w: f64,
    h: f64,
    /// Height of the bars' area (the widget minus the note-name strip).
    plot_h: f64,
    layout: melatonin_audio::spectrum::Layout,
}

impl Frame {
    fn new(cfg: &melatonin_core::config::SpectrumConfig, w: f64, h: f64, bands: usize) -> Self {
        let plot_h = if cfg.note_labels { (h - LABEL_STRIP).max(1.0) } else { h };
        Self {
            w,
            h,
            plot_h,
            layout: melatonin_audio::spectrum::Layout::new(cfg, bands, w),
        }
    }
}

fn set_color(cr: &gtk::cairo::Context, c: melatonin_core::theme::Color, alpha: f64) {
    let (r, g, b, a) = c.to_f64();
    cr.set_source_rgba(r, g, b, a * alpha);
}

/// The still parts: shaded piano-key columns, the line at every C, the lines every 10 dB and the note names.
/// They only change with the size, the settings and the colors, so they are drawn into a surface and reused.
fn draw_static_cached(
    cache: &mut Option<(String, gtk::cairo::ImageSurface)>,
    scale: i32,
    cr: &gtk::cairo::Context,
    frame: &Frame,
    cfg: &melatonin_core::config::SpectrumConfig,
    colors: &melatonin_core::theme::SpectrumColors,
) {
    let key = format!(
        "{}x{}@{scale}|{cfg:?}|{:?}|{}",
        frame.w, frame.h, colors.grid, frame.layout.bands
    );
    if cache.as_ref().is_none_or(|(k, _)| *k != key) {
        let surface = gtk::cairo::ImageSurface::create(
            gtk::cairo::Format::ARgb32,
            (frame.w * f64::from(scale)).ceil() as i32,
            (frame.h * f64::from(scale)).ceil() as i32,
        )
        .ok();
        *cache = surface.and_then(|surface| {
            surface.set_device_scale(f64::from(scale), f64::from(scale));
            let layer = gtk::cairo::Context::new(&surface).ok()?;
            draw_static(&layer, frame, cfg, colors);
            drop(layer);
            Some((key, surface))
        });
    }
    match cache {
        Some((_, surface)) => {
            let _ = cr.set_source_surface(&*surface, 0.0, 0.0);
            let _ = cr.paint();
        }
        // No surface (out of memory): draw directly.
        None => draw_static(cr, frame, cfg, colors),
    }
}

fn draw_static(
    cr: &gtk::cairo::Context,
    f: &Frame,
    cfg: &melatonin_core::config::SpectrumConfig,
    colors: &melatonin_core::theme::SpectrumColors,
) {
    use melatonin_audio::spectrum as sp;
    let musical = cfg.style == melatonin_core::config::SpectrumStyle::Musical;
    let first = cfg.note_min.clamp(0, 143);
    cr.set_antialias(gtk::cairo::Antialias::None);
    cr.set_line_width(1.0);
    if musical {
        // The keys' columns.
        for i in 0..f.layout.bands {
            let black = sp::is_black_key(first + i as i32);
            if (black && !cfg.black_keys) || (!black && !cfg.white_keys) {
                continue;
            }
            set_color(cr, colors.labels, if black { 0.06 } else { 0.157 });
            cr.rectangle(f.layout.slot_x(i), 0.0, (f.layout.pitch - 1.0).max(1.0), f.plot_h);
            let _ = cr.fill();
        }
        if cfg.octave_grid {
            set_color(cr, colors.grid, 1.0);
            for i in (0..f.layout.bands).filter(|i| sp::is_c(first + *i as i32)) {
                let x = f.layout.slot_x(i).round() + 0.5;
                cr.move_to(x, 0.0);
                cr.line_to(x, f.plot_h);
            }
            let _ = cr.stroke();
        }
    }
    if cfg.grid {
        set_color(cr, colors.grid, 1.0);
        for (y, _) in sp::grid_lines(cfg, f.plot_h, 10.0) {
            let y = (y.round() + 0.5).min(f.plot_h - 0.5);
            cr.move_to(0.0, y);
            cr.line_to(f.w, y);
        }
        let _ = cr.stroke();
    }
    if cfg.note_labels && musical {
        cr.set_antialias(gtk::cairo::Antialias::Default);
        cr.set_font_size(9.0);
        set_color(cr, colors.labels, 1.0);
        // Every note when they are far enough apart, otherwise every C.
        let every_note = f.layout.pitch >= 24.0;
        for i in 0..f.layout.bands {
            let note = first + i as i32;
            if !(every_note || sp::is_c(note)) {
                continue;
            }
            let text = sp::index_name(note);
            if let Ok(ext) = cr.text_extents(&text) {
                let x = f.layout.slot_x(i) + f.layout.pitch / 2.0 - ext.width() / 2.0;
                if x >= 0.0 && x + ext.width() <= f.w {
                    cr.move_to(x, f.h - 3.0);
                    let _ = cr.show_text(&text);
                }
            }
        }
    }
}

/// The bars (or the curve) and the peaks.
fn draw_bars(
    cr: &gtk::cairo::Context,
    f: &Frame,
    cfg: &melatonin_core::config::SpectrumConfig,
    colors: &melatonin_core::theme::SpectrumColors,
    an: &SpectrumAnalyzer,
) {
    use melatonin_core::config::{SpectrumDraw, SpectrumStyle};
    let bars: Vec<f64> = an.bars().collect();
    if bars.is_empty() {
        return;
    }
    let l = &f.layout;
    // Vertical gradient from the theme (bottom → top).
    let grad = gtk::cairo::LinearGradient::new(0.0, f.plot_h, 0.0, 0.0);
    let stops = &colors.gradient;
    for (i, c) in stops.iter().enumerate() {
        let (r, g, b, a) = c.to_f64();
        grad.add_color_stop_rgba(i as f64 / (stops.len().max(2) - 1) as f64, r, g, b, a);
    }
    let _ = cr.set_source(&grad);
    cr.set_antialias(gtk::cairo::Antialias::None);
    cr.set_line_width(1.0);
    let top = |v: f64| f.plot_h - (v.clamp(0.0, 1.0) * f.plot_h);
    if cfg.style == SpectrumStyle::Musical {
        for (i, v) in bars.iter().enumerate() {
            let bh = (v.clamp(0.0, 1.0) * f.plot_h).floor();
            if bh < 1.0 {
                continue;
            }
            let x = l.slot_x(i).round() + l.bar_x;
            match cfg.draw {
                SpectrumDraw::Fill => cr.rectangle(x, f.plot_h - bh, l.bar_w, bh),
                SpectrumDraw::Outline => cr.rectangle(x + 0.5, f.plot_h - bh + 0.5, (l.bar_w - 1.0).max(0.0), bh - 1.0),
                SpectrumDraw::Led => {
                    let mut y = f.plot_h;
                    while y > f.plot_h - bh {
                        cr.rectangle(x, y - 1.0, l.bar_w, 1.0);
                        y -= 2.0;
                    }
                }
            }
        }
        if cfg.draw == SpectrumDraw::Outline {
            let _ = cr.stroke();
        } else {
            let _ = cr.fill();
        }
    } else {
        // Solid: one curve through the tops of the bands.
        cr.set_antialias(gtk::cairo::Antialias::Default);
        let point = |i: usize| (l.slot_x(i) + l.pitch / 2.0, top(bars[i]));
        let path = |close: bool| {
            let (x0, y0) = point(0);
            if close {
                cr.move_to(x0, f.plot_h);
                cr.line_to(x0, y0);
            } else {
                cr.move_to(x0, y0);
            }
            for i in 1..bars.len() {
                let (x, y) = point(i);
                cr.line_to(x, y);
            }
            if close {
                cr.line_to(point(bars.len() - 1).0, f.plot_h);
                cr.close_path();
            }
        };
        match cfg.draw {
            SpectrumDraw::Fill => {
                path(true);
                let _ = cr.fill();
            }
            SpectrumDraw::Outline => {
                path(false);
                let _ = cr.stroke();
            }
            SpectrumDraw::Led => {
                // The filled area, cut into thin lines.
                path(true);
                cr.save().ok();
                cr.clip();
                cr.set_antialias(gtk::cairo::Antialias::None);
                let mut y = f.plot_h;
                while y > 0.0 {
                    cr.rectangle(0.0, y - 1.0, f.w, 1.0);
                    y -= 2.0;
                }
                let _ = cr.fill();
                cr.restore().ok();
            }
        }
        cr.set_antialias(gtk::cairo::Antialias::None);
    }

    if cfg.peaks {
        if cfg.peak_color {
            set_color(cr, colors.peak, 1.0);
        } else {
            let _ = cr.set_source(&grad);
        }
        for (i, p) in an.peaks().enumerate().take(l.bands) {
            if p > 0.0 {
                let y = top(p).min(f.plot_h - 1.0).floor();
                cr.rectangle(l.slot_x(i).round() + l.bar_x, y, l.bar_w, 1.0);
            }
        }
        let _ = cr.fill();
    }
}

/// The hovered bar's column, the octave lines through it, and the readout in the corner away from the pointer.
fn draw_hover(
    cr: &gtk::cairo::Context,
    f: &Frame,
    cfg: &melatonin_core::config::SpectrumConfig,
    colors: &melatonin_core::theme::SpectrumColors,
    an: &SpectrumAnalyzer,
    px: f64,
    py: f64,
) {
    let Some(hover) = melatonin_audio::spectrum::hover_at(cfg, &an.frequencies, px, py, f.w, f.plot_h) else {
        return;
    };
    let l = &f.layout;
    set_color(cr, colors.labels, 0.15);
    cr.rectangle(l.slot_x(hover.band), 0.0, l.pitch.max(1.0), f.plot_h);
    let _ = cr.fill();
    if cfg.hover_octaves && cfg.style == melatonin_core::config::SpectrumStyle::Musical {
        cr.set_antialias(gtk::cairo::Antialias::None);
        cr.set_line_width(1.0);
        set_color(cr, colors.peak, 1.0);
        for b in melatonin_audio::spectrum::octave_bands(hover.band, l.bands) {
            let x = l.slot_x(b).round() + 0.5;
            cr.move_to(x, 0.0);
            cr.line_to(x, f.plot_h);
        }
        let _ = cr.stroke();
    }
    let text = hover.readout();
    cr.set_antialias(gtk::cairo::Antialias::Default);
    cr.set_font_size(11.0);
    if let Ok(ext) = cr.text_extents(&text) {
        let x = if px > f.w / 2.0 { 6.0 } else { f.w - ext.width() - 6.0 };
        set_color(cr, colors.labels, 1.0);
        cr.move_to(x, ext.height() + 4.0);
        let _ = cr.show_text(&text);
    }
}

/// The on/off settings in the right-click menu: (key under `[spectrum]`, label).
const BOOLS: [(&str, &str); 11] = [
    ("peaks", "Peak markers"),
    ("peak_color", "Peaks in the peak color"),
    ("bar_gravity", "Bars fall slowly"),
    ("gaps", "Gaps between bars"),
    ("grid", "Lines every 10 dB"),
    ("white_keys", "Shade white keys"),
    ("black_keys", "Shade black keys"),
    ("octave_grid", "Line at every C"),
    ("hover_octaves", "Octave lines under the pointer"),
    ("note_labels", "Note names"),
    ("hover", "Show note and level under the pointer"),
];

/// How the on/off settings are grouped in the menu (section title, keys).
const BOOL_SECTIONS: &[(&str, &[&str])] = &[
    ("Bars", &["peaks", "peak_color", "bar_gravity", "gaps"]),
    (
        "Background",
        &["grid", "white_keys", "black_keys", "octave_grid", "note_labels"],
    ),
    ("Pointer", &["hover", "hover_octaves"]),
];

type Options = &'static [(&'static str, &'static str)];

/// The settings with a short list of values: (key, menu section title, (value, label)s, stored as a number).
const CHOICES: [(&str, &str, Options, bool); 6] = [
    (
        "style",
        "Style",
        &[("musical", "One bar per note"), ("solid", "Continuous curve")],
        false,
    ),
    (
        "draw",
        "Drawing",
        &[("fill", "Filled"), ("outline", "Outline"), ("led", "LED lines")],
        false,
    ),
    (
        "align",
        "Bar position",
        &[("left", "Left"), ("center", "Center"), ("right", "Right")],
        false,
    ),
    (
        "bar_width_px",
        "Bar width",
        &[
            ("0", "Fit the window"),
            ("2", "2 px"),
            ("3", "3 px"),
            ("4", "4 px"),
            ("6", "6 px"),
            ("8", "8 px"),
            ("12", "12 px"),
        ],
        true,
    ),
    (
        "gap_px",
        "Gap",
        &[("1", "1 px"), ("2", "2 px"), ("3", "3 px"), ("4", "4 px")],
        true,
    ),
    (
        "spacing_px",
        "Space around bars",
        &[("0", "None"), ("1", "1 px"), ("2", "2 px"), ("3", "3 px")],
        true,
    ),
];

/// Heights offered in the right-click menu: (action value, label, pixels).
const HEIGHTS: [(&str, &str, u32); 3] = [
    ("small", "Small", 64),
    ("medium", "Medium", 96),
    ("large", "Large", 160),
];

/// The `spectrum.*` actions behind the right-click menu, and the menu itself (plan 10.6.2).
/// Every choice is written to the overrides file through the window's config writer.
fn install_menu(ctx: &Ctx, area: &gtk::DrawingArea, state: &Shared) -> gtk::gio::SimpleActionGroup {
    use gtk::gio;
    let group = gio::SimpleActionGroup::new();
    // Toggles (spectrum.<key>).
    for key in BOOLS.iter().map(|b| b.0) {
        let action = gio::SimpleAction::new_stateful(key, None, &false.to_variant());
        let ctx = ctx.clone();
        action.connect_activate(move |a, _| {
            let now = a.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
            ctx.set_config_bool(&["spectrum", key], !now);
        });
        group.add_action(&action);
    }
    // Choices stored as text or as a number (spectrum.<key>).
    for (key, _, _, numeric) in CHOICES {
        let action = gio::SimpleAction::new_stateful(key, Some(gtk::glib::VariantTy::STRING), &"".to_variant());
        let ctx = ctx.clone();
        action.connect_activate(move |_, p| {
            let Some(v) = p.and_then(|p| p.str()) else { return };
            let item = match (numeric, v.parse::<i64>()) {
                (true, Ok(n)) => toml_edit::value(n),
                (true, Err(_)) => return,
                (false, _) => toml_edit::value(v),
            };
            ctx.set_config_item(&["spectrum", key], item);
        });
        group.add_action(&action);
    }
    // Color scheme: theme | classic.
    let colors = gio::SimpleAction::new_stateful("colors", Some(gtk::glib::VariantTy::STRING), &"theme".to_variant());
    {
        let ctx = ctx.clone();
        colors.connect_activate(move |_, p| {
            if let Some(v) = p.and_then(|p| p.str()) {
                ctx.set_config_item(&["spectrum", "colors"], toml_edit::value(v));
            }
        });
    }
    group.add_action(&colors);
    // Height presets.
    let height = gio::SimpleAction::new_stateful("height", Some(gtk::glib::VariantTy::STRING), &"medium".to_variant());
    {
        let ctx = ctx.clone();
        height.connect_activate(move |_, p| {
            if let Some((_, _, px)) = p.and_then(|p| p.str()).and_then(|v| HEIGHTS.iter().find(|h| h.0 == v)) {
                ctx.set_config_item(&["interface", "spectrum_height"], toml_edit::value(i64::from(*px)));
            }
        });
    }
    group.add_action(&height);
    area.insert_action_group("spectrum", Some(&group));
    sync_menu_state(&group, &state.borrow().config);

    let menu = gio::Menu::new();
    let colors = gio::Menu::new();
    colors.append(Some("Theme colors"), Some("spectrum.colors::theme"));
    colors.append(Some("Classic (original plugin)"), Some("spectrum.colors::classic"));
    menu.append_section(Some("Colors"), &colors);
    for (section, keys) in BOOL_SECTIONS {
        let m = gio::Menu::new();
        for key in *keys {
            if let Some((k, label)) = BOOLS.iter().find(|b| b.0 == *key).map(|b| (b.0, b.1)) {
                m.append(Some(label), Some(&format!("spectrum.{k}")));
            }
        }
        menu.append_section(Some(section), &m);
    }
    for (key, title, options, _) in CHOICES {
        let m = gio::Menu::new();
        for (value, label) in options.iter() {
            m.append(Some(label), Some(&format!("spectrum.{key}::{value}")));
        }
        menu.append_section(Some(title), &m);
    }
    let heights = gio::Menu::new();
    for (value, label, _) in HEIGHTS {
        heights.append(Some(label), Some(&format!("spectrum.height::{value}")));
    }
    menu.append_section(Some("Height"), &heights);

    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_SECONDARY);
    let weak = area.downgrade();
    click.connect_pressed(move |_, _, x, y| {
        let Some(area) = weak.upgrade() else { return };
        let pop = gtk::PopoverMenu::from_model(Some(&menu));
        pop.set_parent(&area);
        pop.set_has_arrow(false);
        pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        pop.connect_closed(|p| {
            let p = p.clone();
            gtk::glib::idle_add_local_once(move || p.unparent());
        });
        pop.popup();
    });
    area.add_controller(click);
    group
}

/// Show the current settings as the menu's check marks and radio buttons.
fn sync_menu_state(group: &gtk::gio::SimpleActionGroup, cfg: &melatonin_core::config::Config) {
    use gtk::gio::prelude::*;
    let set_bool = |name: &str, on: bool| {
        if let Some(a) = group.lookup_action(name).and_downcast::<gtk::gio::SimpleAction>() {
            a.set_state(&on.to_variant());
        }
    };
    for (key, on) in [
        ("peaks", cfg.spectrum.peaks),
        ("peak_color", cfg.spectrum.peak_color),
        ("bar_gravity", cfg.spectrum.bar_gravity),
        ("gaps", cfg.spectrum.gaps),
        ("grid", cfg.spectrum.grid),
        ("white_keys", cfg.spectrum.white_keys),
        ("black_keys", cfg.spectrum.black_keys),
        ("octave_grid", cfg.spectrum.octave_grid),
        ("hover_octaves", cfg.spectrum.hover_octaves),
        ("note_labels", cfg.spectrum.note_labels),
        ("hover", cfg.spectrum.hover),
    ] {
        set_bool(key, on);
    }
    let set_str = |name: &str, v: &str| {
        if let Some(a) = group.lookup_action(name).and_downcast::<gtk::gio::SimpleAction>() {
            a.set_state(&v.to_variant());
        }
    };
    set_str(
        "colors",
        match cfg.spectrum.colors {
            melatonin_core::config::SpectrumColorScheme::Theme => "theme",
            melatonin_core::config::SpectrumColorScheme::Classic => "classic",
        },
    );
    let c = &cfg.spectrum;
    for (key, value) in [
        (
            "style",
            if c.style == SpectrumStyle::Musical {
                "musical"
            } else {
                "solid"
            },
        ),
        (
            "draw",
            match c.draw {
                SpectrumDraw::Fill => "fill",
                SpectrumDraw::Outline => "outline",
                SpectrumDraw::Led => "led",
            },
        ),
        (
            "align",
            match c.align {
                SpectrumAlign::Left => "left",
                SpectrumAlign::Center => "center",
                SpectrumAlign::Right => "right",
            },
        ),
    ] {
        set_str(key, value);
    }
    for (key, value) in [
        ("bar_width_px", c.bar_width_px),
        ("gap_px", c.gap_px),
        ("spacing_px", c.spacing_px),
    ] {
        set_str(key, &value.to_string());
    }
    let h = cfg.interface.spectrum_height;
    // The preset nearest to the configured height.
    let nearest = HEIGHTS
        .iter()
        .min_by_key(|(_, _, px)| px.abs_diff(h))
        .map_or("medium", |h| h.0);
    set_str("height", nearest);
}
