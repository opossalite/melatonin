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

#[derive(Clone)]
pub struct Spectrum {
    area: gtk::DrawingArea,
}

struct Inner {
    analyzer: Option<SpectrumAnalyzer>,
    last_update: Instant,
    last_audio: Instant,
}

impl Spectrum {
    pub fn new(state: Shared, handle: ServiceHandle) -> Self {
        let height = state.borrow().config.interface.spectrum_height as i32;
        let area = gtk::DrawingArea::builder().content_height(height).hexpand(true).build();
        area.add_css_class("mel-spectrum");
        area.set_visible(state.borrow().config.interface.show_spectrum);
        area.update_property(&[gtk::accessible::Property::Label("Musical spectrum")]);
        let inner = Rc::new(RefCell::new(Inner {
            analyzer: None,
            last_update: Instant::now(),
            last_audio: Instant::now(),
        }));

        {
            let (inner, state) = (inner.clone(), state.clone());
            area.add_tick_callback(move |area, _clock| {
                let cfg = state.borrow().config.spectrum.clone();
                let mut g = inner.borrow_mut();
                if g.last_update.elapsed() < Duration::from_millis(cfg.refresh_ms as u64) {
                    return gtk::glib::ControlFlow::Continue;
                }
                g.last_update = Instant::now();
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
                let theme = state.borrow().theme.clone();
                let (r, g, b, a) = theme.spectrum.background.to_f64();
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
                let stops = &theme.spectrum.gradient;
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

                let (r, g, b, a) = theme.spectrum.peak.to_f64();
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

        Self { area }
    }

    /// Re-read the settings that were only applied once at construction.
    pub fn apply_config(&self, state: &Shared) {
        let i = &state.borrow().config.interface;
        self.area.set_visible(i.show_spectrum);
        self.area.set_content_height(i.spectrum_height as i32);
    }

    pub fn widget(&self) -> &gtk::DrawingArea {
        &self.area
    }
}
