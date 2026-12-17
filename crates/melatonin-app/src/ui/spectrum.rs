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
use melatonin_service::ServiceHandle;

use super::Shared;
use super::ctx::Ctx;

#[derive(Clone)]
pub struct Spectrum {
    area: gtk::DrawingArea,
    inner: std::rc::Weak<RefCell<Inner>>,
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
        let height = state.borrow().config.spectrum.height as i32;
        let area = gtk::DrawingArea::builder().content_height(height).hexpand(true).build();
        area.add_css_class("mel-spectrum");
        area.set_visible(state.borrow().config.interface.show_spectrum);
        area.update_property(&[gtk::accessible::Property::Label("Musical spectrum")]);
        install_menu(ctx, &area);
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
                        // Also when the width needs another number of bars (two per note on wide windows).
                        let bands = melatonin_audio::spectrum::band_count_for(&cfg, area.width().max(1) as usize);
                        let needs_new = g
                            .analyzer
                            .as_ref()
                            .is_none_or(|a| a.sample_rate() != w.rate || a.band_count() != bands);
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
                let border = theme.colors.border;
                // The theme's colors, the original plugin's, or the user's own (settings window).
                let colors = melatonin_core::theme::spectrum_colors(&theme.spectrum, cfg.colors, &cfg.custom_colors);
                let mut st = inner.borrow_mut();
                let bands = st.analyzer.as_ref().map_or_else(
                    || melatonin_audio::spectrum::band_count_for(&cfg, w.max(1) as usize),
                    SpectrumAnalyzer::band_count,
                );
                let frame = Frame::new(&cfg, f64::from(w), f64::from(h), bands);
                let (r, g, b, a) = colors.background.to_f64();
                cr.set_source_rgba(r, g, b, a);
                let _ = cr.paint();
                draw_static_cached(&mut st.static_layer, area.scale_factor(), cr, &frame, &cfg, &colors);
                let Some(an) = st.analyzer.as_ref() else { return };
                draw_bars(cr, &frame, &cfg, &colors, an);
                // A 1 px line along the top edge separates the spectrum from the content above it.
                set_color(cr, border, 1.0);
                cr.set_antialias(gtk::cairo::Antialias::None);
                cr.rectangle(0.0, 0.0, f64::from(w), 1.0);
                let _ = cr.fill();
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
        }
    }

    /// Re-read the settings that were only applied once at construction.
    pub fn apply_config(&self, state: &Shared) {
        let (show, height) = {
            let st = state.borrow();
            (st.config.interface.show_spectrum, st.config.spectrum.height)
        };
        self.area.set_visible(show);
        self.area.set_content_height(height as i32);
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
        // The keys' columns (one per note, across all of its bars).
        let l = &f.layout;
        for i in (0..l.bands).filter(|i| l.starts_note(*i)) {
            let black = sp::is_black_key(first + l.note_of(i) as i32);
            if (black && !cfg.black_keys) || (!black && !cfg.white_keys) {
                continue;
            }
            set_color(cr, colors.labels, if black { 0.06 } else { 0.157 });
            let (left, right) = l.note_edges(i);
            cr.rectangle(left, 0.0, right - left, f.plot_h);
            let _ = cr.fill();
        }
        if cfg.octave_grid {
            set_color(cr, colors.grid, 1.0);
            for i in (0..l.bands).filter(|i| l.starts_note(*i) && sp::is_c(first + l.note_of(*i) as i32)) {
                let x = f.layout.slot_edges(i).0 + 0.5;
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
    if cfg.labels_left || cfg.labels_right {
        cr.set_antialias(gtk::cairo::Antialias::Default);
        cr.set_font_size(9.0);
        set_color(cr, colors.labels, 0.8);
        for (y, db) in sp::grid_lines(cfg, f.plot_h, 10.0) {
            let text = format!("{db:.0}");
            let Ok(ext) = cr.text_extents(&text) else { continue };
            // Hugging the line from below, except the top one, which would leave the widget.
            let ty = (y + ext.height() + 2.0).min(f.plot_h - 1.0);
            if cfg.labels_left {
                cr.move_to(3.0, ty);
                let _ = cr.show_text(&text);
            }
            if cfg.labels_right {
                cr.move_to(f.w - ext.width() - 3.0, ty);
                let _ = cr.show_text(&text);
            }
        }
    }
    if cfg.note_labels && musical {
        cr.set_antialias(gtk::cairo::Antialias::Default);
        cr.set_font_size(9.0);
        set_color(cr, colors.labels, 1.0);
        // Every note when they are far enough apart, otherwise every C.
        let l = &f.layout;
        let every_note = l.pitch * l.per_note as f64 >= 24.0;
        for i in (0..l.bands).filter(|i| l.starts_note(*i)) {
            let note = first + l.note_of(i) as i32;
            if !(every_note || sp::is_c(note)) {
                continue;
            }
            let text = sp::index_name(note);
            if let Ok(ext) = cr.text_extents(&text) {
                let (left, right) = l.note_edges(i);
                let x = (left + right) / 2.0 - ext.width() / 2.0;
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
            let (x, right) = l.bar_edges(i);
            let bar_w = right - x;
            match cfg.draw {
                SpectrumDraw::Fill => cr.rectangle(x, f.plot_h - bh, bar_w, bh),
                SpectrumDraw::Outline => cr.rectangle(x + 0.5, f.plot_h - bh + 0.5, (bar_w - 1.0).max(0.0), bh - 1.0),
                SpectrumDraw::Led => {
                    let mut y = f.plot_h;
                    while y > f.plot_h - bh {
                        cr.rectangle(x, y - 1.0, bar_w, 1.0);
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
                let (x, right) = l.bar_edges(i);
                cr.rectangle(x, y, right - x, 1.0);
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
    let (left, right) = l.slot_edges(hover.band);
    set_color(cr, colors.labels, 0.15);
    cr.rectangle(left, 0.0, right - left, f.plot_h);
    let _ = cr.fill();
    if cfg.hover_octaves && cfg.style == melatonin_core::config::SpectrumStyle::Musical {
        cr.set_antialias(gtk::cairo::Antialias::None);
        cr.set_line_width(1.0);
        set_color(cr, colors.peak, 1.0);
        for b in melatonin_audio::spectrum::octave_bands(hover.band, l.bands, l.per_note) {
            let x = l.slot_edges(b).0 + 0.5;
            cr.move_to(x, 0.0);
            cr.line_to(x, f.plot_h);
        }
        let _ = cr.stroke();
    }
    // Only the note's name, above the pointer (the arrow points down-right from it and would cover the text),
    // on a backing so it stays legible over the bars.
    let text = &hover.note;
    cr.set_antialias(gtk::cairo::Antialias::Default);
    cr.set_font_size(11.0);
    if let Ok(ext) = cr.text_extents(text) {
        let (x, y) = hover_label_pos(px, py, f.w, f.plot_h, ext.width(), ext.height());
        let pad = 3.0;
        set_color(cr, colors.background, 0.85);
        cr.rectangle(
            x - pad,
            y - ext.height() - pad,
            ext.width() + 2.0 * pad,
            ext.height() + 2.0 * pad,
        );
        let _ = cr.fill();
        set_color(cr, colors.labels, 1.0);
        cr.move_to(x - ext.x_bearing(), y);
        let _ = cr.show_text(text);
    }
}

/// Where the hover label goes: left edge and baseline for a text of `tw`×`th` in a `w`×`h` plot. Above the
/// pointer, clear of the cursor arrow; below the whole arrow when there is no room above. Always inside the plot.
fn hover_label_pos(px: f64, py: f64, w: f64, h: f64, tw: f64, th: f64) -> (f64, f64) {
    /// Gap between the pointer and the label's bottom when above.
    const ABOVE: f64 = 10.0;
    /// A cursor arrow is about this tall below its hotspot.
    const CURSOR: f64 = 26.0;
    let x = (px - tw / 2.0).clamp(4.0, (w - tw - 4.0).max(4.0));
    let above = py - ABOVE;
    let y = if above - th >= 4.0 { above } else { py + CURSOR + th };
    (x, y.clamp(th + 4.0, (h - 4.0).max(th + 4.0)))
}

/// Right-clicking the spectrum offers its settings window (B3.6).
fn install_menu(ctx: &Ctx, area: &gtk::DrawingArea) {
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_SECONDARY);
    let weak = area.downgrade();
    let ctx = ctx.clone();
    click.connect_pressed(move |_, _, x, y| {
        let Some(area) = weak.upgrade() else { return };
        let item = super::views::menu_item("Spectrum settings…");
        let pop = gtk::Popover::new();
        pop.set_child(Some(&item));
        pop.set_parent(&area);
        pop.set_has_arrow(false);
        pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        {
            let (ctx, area, pop) = (ctx.clone(), area.clone(), pop.clone());
            item.connect_clicked(move |_| {
                pop.popdown();
                super::spectrum_settings::open(&ctx, &area);
            });
        }
        pop.connect_closed(|p| {
            let p = p.clone();
            gtk::glib::idle_add_local_once(move || p.unparent());
        });
        pop.popup();
    });
    area.add_controller(click);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_label_stays_off_the_pointer() {
        // Room above: the label's whole box is above the pointer.
        let (_, y) = hover_label_pos(100.0, 80.0, 400.0, 160.0, 20.0, 9.0);
        assert!(y <= 80.0 - 10.0);
        // Near the top: below the cursor arrow, not over it.
        let (_, y) = hover_label_pos(100.0, 5.0, 400.0, 160.0, 20.0, 9.0);
        assert!(y - 9.0 >= 5.0 + 20.0);
        // Kept inside horizontally.
        let (x, _) = hover_label_pos(1.0, 80.0, 400.0, 160.0, 20.0, 9.0);
        assert!(x >= 4.0);
        let (x, _) = hover_label_pos(399.0, 80.0, 400.0, 160.0, 20.0, 9.0);
        assert!(x + 20.0 <= 396.0);
    }
}
