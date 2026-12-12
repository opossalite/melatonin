//! The waveform seek bar (spec §9, plan 7.8): peaks drawn as mirrored bars, played part and the
//! rest in the theme's waveform colours. Click or drag to seek (the seek is sent when the button
//! is released, so dragging does not flood the player), ←/→ jump 5 s. Without peaks (not decoded
//! yet, or undecodable) it falls back to a thin progress line.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use melatonin_service::{PlayerCommand, ServiceHandle};

use super::Shared;

/// How far the arrow keys seek.
pub const KEY_STEP_MS: u64 = 5000;
const BAR_W: f64 = 3.0;
const BAR_GAP: f64 = 1.0;

/// `n` bars from `peaks` (0..=255 each), each the loudest peak of its share, as 0.0..=1.0.
pub fn bars(peaks: &[u8], n: usize) -> Vec<f32> {
    if peaks.is_empty() || n == 0 {
        return Vec::new();
    }
    (0..n)
        .map(|i| {
            let a = i * peaks.len() / n;
            let b = (((i + 1) * peaks.len()).div_ceil(n)).clamp(a + 1, peaks.len());
            f32::from(*peaks[a..b].iter().max().unwrap_or(&0)) / 255.0
        })
        .collect()
}

/// Position in 0.0..=1.0 for a pointer at `x` in a bar `width` wide.
pub fn fraction_at(x: f64, width: f64) -> f64 {
    if width <= 0.0 { 0.0 } else { (x / width).clamp(0.0, 1.0) }
}

/// Position after a key press: `delta_ms` from `pos_ms`, kept inside the track.
pub fn step(pos_ms: u64, delta_ms: i64, duration_ms: u64) -> u64 {
    (pos_ms as i64 + delta_ms).clamp(0, duration_ms as i64) as u64
}

#[derive(Default)]
struct St {
    peaks: Vec<u8>,
    fraction: f64,
    duration_ms: Option<u64>,
}

#[derive(Clone)]
pub struct SeekBar {
    area: gtk::DrawingArea,
    st: Rc<RefCell<St>>,
    dragging: Rc<Cell<bool>>,
}

impl SeekBar {
    pub fn new(state: Shared, handle: ServiceHandle) -> Self {
        let area = gtk::DrawingArea::builder()
            .accessible_role(gtk::AccessibleRole::Slider)
            .focusable(true)
            .hexpand(true)
            .height_request(40)
            .tooltip_text("Seek")
            .build();
        area.add_css_class("mel-seek");
        area.update_property(&[
            gtk::accessible::Property::Label("Seek"),
            gtk::accessible::Property::ValueMin(0.0),
            gtk::accessible::Property::ValueMax(1.0),
            gtk::accessible::Property::ValueNow(0.0),
        ]);
        let this = SeekBar {
            area,
            st: Rc::default(),
            dragging: Rc::default(),
        };

        {
            let (st, state) = (this.st.clone(), state.clone());
            this.area.set_draw_func(move |_, cr, w, h| {
                let theme = state.borrow().theme.clone();
                let st = st.borrow();
                let (w, h) = (f64::from(w), f64::from(h));
                let played_x = st.fraction * w;
                let (r, g, b, a) = theme.spectrum.waveform_played.to_f64();
                let (ur, ug, ub, ua) = theme.spectrum.waveform_unplayed.to_f64();
                if st.peaks.is_empty() {
                    let y = h / 2.0 - 2.0;
                    cr.set_source_rgba(ur, ug, ub, ua);
                    cr.rectangle(0.0, y, w, 4.0);
                    let _ = cr.fill();
                    cr.set_source_rgba(r, g, b, a);
                    cr.rectangle(0.0, y, played_x, 4.0);
                    let _ = cr.fill();
                } else {
                    let n = ((w / (BAR_W + BAR_GAP)) as usize).max(1);
                    for (i, v) in bars(&st.peaks, n).into_iter().enumerate() {
                        let x = i as f64 * (BAR_W + BAR_GAP);
                        let half = (f64::from(v) * h / 2.0).max(1.0);
                        let (r, g, b, a) = if x + BAR_W / 2.0 <= played_x {
                            (r, g, b, a)
                        } else {
                            (ur, ug, ub, ua)
                        };
                        cr.set_source_rgba(r, g, b, a);
                        cr.rectangle(x, h / 2.0 - half, BAR_W, half * 2.0);
                        let _ = cr.fill();
                    }
                }
                let (cr_r, cr_g, cr_b, cr_a) = theme.spectrum.waveform_cursor.to_f64();
                cr.set_source_rgba(cr_r, cr_g, cr_b, cr_a);
                cr.rectangle((played_x - 1.0).max(0.0), 0.0, 2.0, h);
                let _ = cr.fill();
            });
        }

        // Click and drag: show the target while the button is down, seek on release.
        let drag = gtk::GestureDrag::new();
        drag.set_button(gtk::gdk::BUTTON_PRIMARY);
        let start_x = Rc::new(Cell::new(0.0));
        {
            let (this2, start_x) = (this.clone(), start_x.clone());
            drag.connect_drag_begin(move |_, x, _| {
                start_x.set(x);
                this2.dragging.set(true);
                this2.area.grab_focus();
                this2.set_fraction_raw(fraction_at(x, f64::from(this2.area.width())));
            });
        }
        {
            let (this2, start_x) = (this.clone(), start_x.clone());
            drag.connect_drag_update(move |_, dx, _| {
                this2.set_fraction_raw(fraction_at(start_x.get() + dx, f64::from(this2.area.width())));
            });
        }
        {
            let (this2, handle, start_x) = (this.clone(), handle.clone(), start_x);
            drag.connect_drag_end(move |_, dx, _| {
                this2.dragging.set(false);
                let f = fraction_at(start_x.get() + dx, f64::from(this2.area.width()));
                if let Some(d) = this2.st.borrow().duration_ms {
                    handle.player(PlayerCommand::Seek((f * d as f64) as u64));
                }
            });
        }
        this.area.add_controller(drag);

        let keys = gtk::EventControllerKey::new();
        {
            let (this2, handle) = (this.clone(), handle);
            keys.connect_key_pressed(move |_, key, _, _| {
                let delta = match key {
                    gtk::gdk::Key::Left => -(KEY_STEP_MS as i64),
                    gtk::gdk::Key::Right => KEY_STEP_MS as i64,
                    _ => return gtk::glib::Propagation::Proceed,
                };
                if let (Some(d), Some(pos)) = (this2.st.borrow().duration_ms, handle.clock.position_ms()) {
                    handle.player(PlayerCommand::Seek(step(pos, delta, d)));
                }
                gtk::glib::Propagation::Stop
            });
        }
        this.area.add_controller(keys);
        this
    }

    pub fn widget(&self) -> &gtk::DrawingArea {
        &self.area
    }

    pub fn set_peaks(&self, peaks: Vec<u8>) {
        self.st.borrow_mut().peaks = peaks;
        self.area.queue_draw();
    }

    pub fn clear(&self) {
        self.set_peaks(Vec::new());
        self.set_fraction_raw(0.0);
    }

    pub fn set_duration(&self, ms: Option<u64>) {
        self.st.borrow_mut().duration_ms = ms;
    }

    /// The playback position (ignored while the user is dragging).
    pub fn set_position(&self, pos_ms: u64) {
        if self.dragging.get() {
            return;
        }
        let f = self
            .st
            .borrow()
            .duration_ms
            .filter(|d| *d > 0)
            .map_or(0.0, |d| pos_ms as f64 / d as f64);
        self.set_fraction_raw(f.clamp(0.0, 1.0));
    }

    fn set_fraction_raw(&self, f: f64) {
        self.st.borrow_mut().fraction = f;
        self.area.update_property(&[gtk::accessible::Property::ValueNow(f)]);
        self.area.queue_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_take_the_loudest_peak_of_each_share() {
        let peaks = [0, 255, 10, 20, 100, 50, 0, 0];
        assert_eq!(bars(&peaks, 4), [1.0, 20.0 / 255.0, 100.0 / 255.0, 0.0]);
        assert_eq!(bars(&peaks, 8).len(), 8);
        // More bars than peaks: every bar still gets a peak.
        let wide = bars(&[255, 0], 6);
        assert_eq!(wide.len(), 6);
        assert!(wide.iter().all(|v| *v == 0.0 || *v == 1.0));
        assert!(bars(&[], 4).is_empty() && bars(&peaks, 0).is_empty());
    }

    #[test]
    fn pointer_and_key_positions_stay_in_range() {
        assert_eq!(fraction_at(50.0, 200.0), 0.25);
        assert_eq!(fraction_at(-5.0, 200.0), 0.0);
        assert_eq!(fraction_at(500.0, 200.0), 1.0);
        assert_eq!(fraction_at(10.0, 0.0), 0.0);
        assert_eq!(step(10_000, 5000, 12_000), 12_000);
        assert_eq!(step(2000, -5000, 12_000), 0);
        assert_eq!(step(6000, 5000, 120_000), 11_000);
    }
}
