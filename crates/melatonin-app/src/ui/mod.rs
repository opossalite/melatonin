//! GTK4 + libadwaita user interface. Plain gtk4-rs: widgets are built in code, and state
//! flows one way:
//!
//!   ServiceHandle (commands) ◄── widgets
//!   async_channel<Event> ──► `dispatch` on the GTK main loop ──► widget updates
//!
//! Rules for every UI module:
//! * Never block the main loop: no file I/O, no DB writes, no network here. DB *reads*
//!   for view population are OK when small (one album, the album list).
//! * No hardcoded colors: use the CSS classes from `melatonin_core::theme::CSS_CLASSES`.
//!   Custom drawing reads colors from the current `Theme`.
//! * Every interactive widget gets an accessible label (`update_property(&[Property::Label(..)])`
//!   or a tooltip).

mod artwork;
mod chiplist;
mod ctx;
mod dialogs;
mod dnd;
mod layout;
mod mpris;
mod nav;
mod nowplaying;
mod playbar;
mod profiles;
mod readable;
mod reload;
mod router;
mod search;
mod settings;
mod spectrum;
mod spectrum_settings;
mod tagedit;
mod valuelist;
mod views;
mod waveform;
mod window;

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use melatonin_core::config::Config;
use melatonin_core::paths::AppPaths;
use melatonin_core::theme::{self, Theme, ThemeDirs};

pub const APP_ID: &str = "io.github.opossalite.Melatonin";

/// Shared UI state (main thread only).
pub struct UiState {
    pub config: Config,
    pub theme: Theme,
    pub paths: AppPaths,
    css: gtk::CssProvider,
}

pub type Shared = Rc<RefCell<UiState>>;

pub fn theme_dirs(paths: &AppPaths) -> ThemeDirs {
    ThemeDirs {
        user: paths.user_themes_dir(),
        duplicated: paths.duplicated_themes_dir(),
    }
}

/// Load the configured theme (falling back to the default) and apply its CSS.
pub fn apply_theme(state: &mut UiState) -> Result<(), String> {
    let dirs = theme_dirs(&state.paths);
    let result = theme::load_theme(&dirs, &state.config.interface.theme);
    let (t, err) = match result {
        Ok(t) => (t, None),
        Err(e) => (
            theme::load_theme(&dirs, theme::DEFAULT_THEME).expect("built-in default theme loads"),
            Some(e.to_string()),
        ),
    };
    state.css.load_from_string(&theme::to_css(&t));
    let scheme = match t.meta.variant {
        theme::Variant::Dark => adw::ColorScheme::ForceDark,
        theme::Variant::Light => adw::ColorScheme::ForceLight,
    };
    adw::StyleManager::default().set_color_scheme(scheme);
    state.theme = t;
    err.map_or(Ok(()), Err)
}

pub fn run(paths: AppPaths, config: Config, startup_warnings: Vec<String>) {
    let app = adw::Application::builder().application_id(APP_ID).build();
    let warnings = Rc::new(RefCell::new(Some(startup_warnings)));
    app.connect_activate(move |app| {
        // Single instance: a second launch just presents the existing window.
        if let Some(w) = app.active_window() {
            w.present();
            return;
        }
        let css = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().expect("display"),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        let dirs = theme_dirs(&paths);
        let base_theme = theme::load_theme(&dirs, theme::DEFAULT_THEME).expect("built-in default theme loads");
        let state = Rc::new(RefCell::new(UiState {
            config: config.clone(),
            theme: base_theme,
            paths: paths.clone(),
            css,
        }));
        let mut toasts: Vec<String> = warnings.borrow_mut().take().unwrap_or_default();
        if let Err(e) = apply_theme(&mut state.borrow_mut()) {
            toasts.push(format!("Theme error, using default: {e}"));
        }
        match melatonin_service::start(paths.clone(), config.clone()) {
            Ok((handle, events)) => window::build(app, state, handle, events, toasts),
            Err(e) => {
                let dialog = adw::AlertDialog::new(Some("Melatonin could not start"), Some(&e.to_string()));
                dialog.add_response("close", "Close");
                let win = adw::ApplicationWindow::builder().application(app).build();
                win.present();
                dialog.present(Some(&win));
            }
        }
    });
    app.run_with_args::<&str>(&[]);
}
