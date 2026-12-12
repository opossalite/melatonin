//! Musical spectrum widget (spec §11): a DrawingArea that, on every frame-clock tick
//! (throttled to `spectrum.refresh_ms`), takes the sample window ending at the audible
//! running time from the SpectrumTap, runs the analyzer and redraws with theme colours.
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
    actions: gtk::gio::SimpleActionGroup,
}

struct Inner {
    analyzer: Option<SpectrumAnalyzer>,
    last_update: Instant,
    /// Time banked towards the next analysis tick (a 60 Hz frame clock never hits 25 ms exactly).
    banked: Duration,
    last_audio: Instant,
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
        }));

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
            area.set_draw_func(move |_, cr, w, h| {
                let (theme, scheme) = {
                    let st = state.borrow();
                    (st.theme.clone(), st.config.spectrum.colors)
                };
                // The theme's colours, or the original plugin's (right-click menu).
                let colors = melatonin_core::theme::spectrum_colors(&theme.spectrum, scheme);
                let (r, g, b, a) = colors.background.to_f64();
                cr.set_source_rgba(r, g, b, a);
                let _ = cr.paint();
                let st = inner.borrow();
                let Some(an) = st.analyzer.as_ref() else { return };
                let bars: Vec<f64> = an.bars().collect();
                if bars.is_empty() {
                    return;
                }
                let (w, h) = (w as f64, h as f64);
                let bw = w / bars.len() as f64;
                let gap = if state.borrow().config.spectrum.gaps && bw > 2.0 {
                    1.0
                } else {
                    0.0
                };

                // Vertical gradient from the theme (bottom → top).
                let grad = gtk::cairo::LinearGradient::new(0.0, h, 0.0, 0.0);
                let stops = &colors.gradient;
                for (i, c) in stops.iter().enumerate() {
                    let (r, g, b, a) = c.to_f64();
                    grad.add_color_stop_rgba(i as f64 / (stops.len().max(2) - 1) as f64, r, g, b, a);
                }
                let _ = cr.set_source(&grad);
                for (i, v) in bars.iter().enumerate() {
                    let bh = v * h;
                    cr.rectangle(i as f64 * bw, h - bh, (bw - gap).max(1.0), bh);
                }
                let _ = cr.fill();

                let (r, g, b, a) = colors.peak.to_f64();
                cr.set_source_rgba(r, g, b, a);
                for (i, p) in an.peaks().enumerate() {
                    if p > 0.0 {
                        cr.rectangle(i as f64 * bw, h - p * h, (bw - gap).max(1.0), 1.0);
                    }
                }
                let _ = cr.fill();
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
    for key in ["peaks", "bar_gravity", "gaps"] {
        let action = gio::SimpleAction::new_stateful(key, None, &false.to_variant());
        let ctx = ctx.clone();
        action.connect_activate(move |a, _| {
            let now = a.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
            ctx.set_config_bool(&["spectrum", key], !now);
        });
        group.add_action(&action);
    }
    // Colour scheme: theme | classic.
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
    let colours = gio::Menu::new();
    colours.append(Some("Theme colours"), Some("spectrum.colors::theme"));
    colours.append(Some("Classic (original plugin)"), Some("spectrum.colors::classic"));
    menu.append_section(Some("Colours"), &colours);
    let options = gio::Menu::new();
    options.append(Some("Peak markers"), Some("spectrum.peaks"));
    options.append(Some("Bars fall slowly"), Some("spectrum.bar_gravity"));
    options.append(Some("Gaps between bars"), Some("spectrum.gaps"));
    menu.append_section(None, &options);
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
    set_bool("peaks", cfg.spectrum.peaks);
    set_bool("bar_gravity", cfg.spectrum.bar_gravity);
    set_bool("gaps", cfg.spectrum.gaps);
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
    let h = cfg.interface.spectrum_height;
    // The preset nearest to the configured height.
    let nearest = HEIGHTS
        .iter()
        .min_by_key(|(_, _, px)| px.abs_diff(h))
        .map_or("medium", |h| h.0);
    set_str("height", nearest);
}
