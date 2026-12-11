//! Glue between the GTK app and `melatonin-mpris`: registers the D-Bus player on the GLib
//! main context, feeds it service events and the playback position, and maps "Raise" and
//! "Quit" to the window and application. Media keys arrive through it (the desktop routes
//! them to the active MPRIS player).
//!
//! No D-Bus session (containers, some minimal setups) is not an error: the app just runs
//! without MPRIS.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use melatonin_mpris::{Hooks, Mpris};
use melatonin_service::{Event, ServiceHandle};

/// Holds the application alive while the window is hidden (close-to-background). The guard
/// must exist at most once, whatever the number of times the window is closed.
pub type BackgroundHold = Rc<RefCell<Option<gtk::gio::ApplicationHoldGuard>>>;

#[derive(Clone)]
pub struct MprisLink {
    slot: Rc<RefCell<Option<Mpris>>>,
}

impl MprisLink {
    pub fn on_event(&self, ev: &Event) {
        if let Some(m) = &*self.slot.borrow() {
            m.on_event(ev);
        }
    }
}

pub fn start(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    handle: &ServiceHandle,
    hold: &BackgroundHold,
) -> MprisLink {
    let slot: Rc<RefCell<Option<Mpris>>> = Rc::default();

    let reader = handle.open_reader().ok();
    let hooks = Hooks {
        send: {
            let h = handle.clone();
            Rc::new(move |cmd| h.player(cmd))
        },
        position_ms: {
            let clock = handle.clock.clone();
            Rc::new(move || clock.position_ms())
        },
        lookup: Box::new(move |path| reader.as_ref()?.track_by_path(path).ok().flatten().map(|t| t.meta)),
        raise: {
            let w = window.clone();
            Rc::new(move || w.present())
        },
        quit: {
            let (app, handle, hold) = (app.clone(), handle.clone(), hold.clone());
            Rc::new(move || {
                handle.shutdown();
                hold.borrow_mut().take();
                app.quit();
            })
        },
    };

    {
        let slot = slot.clone();
        gtk::glib::spawn_future_local(async move {
            match melatonin_mpris::start(hooks).await {
                Ok(started) => {
                    gtk::glib::spawn_future_local(started.server);
                    gtk::glib::spawn_future_local(started.updates);
                    *slot.borrow_mut() = Some(started.mpris);
                }
                Err(e) => tracing::warn!("MPRIS unavailable (no D-Bus session bus?): {e}"),
            }
        });
    }

    // Clients read `Position` on demand, so keep the advertised value fresh.
    {
        let (slot, clock) = (slot.clone(), handle.clock.clone());
        gtk::glib::timeout_add_local(melatonin_mpris::model::POSITION_PUSH_INTERVAL, move || {
            if let (Some(m), Some(p)) = (&*slot.borrow(), clock.position_ms()) {
                m.set_position(p);
            }
            gtk::glib::ControlFlow::Continue
        });
    }
    MprisLink { slot }
}
