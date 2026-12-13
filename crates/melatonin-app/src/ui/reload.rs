//! Live reload of the config and the themes (plan 8.1).
//!
//! Watches the config folder (and the folder a symlinked config really lives in), the
//! `overrides/` folder and both theme folders. After a quiet moment the config is re-read: a
//! broken file keeps the previous settings and shows one toast; a good one is pushed to the
//! services (`ServiceHandle::config_changed`) and the theme is re-applied.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk::gio;
use gtk::prelude::*;
use melatonin_core::config::{self, Config, ConfigError, LoadedConfig};
use melatonin_service::ServiceHandle;

use super::{Shared, apply_theme};

/// What a reload attempt should do.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Unchanged,
    Apply(Box<Config>, Vec<String>),
    Failed(String),
}

/// Pure decision: keep the old config when the new one cannot be read.
pub fn decide(current: &Config, loaded: Result<LoadedConfig, ConfigError>) -> Outcome {
    match loaded {
        Err(e) => Outcome::Failed(e.to_string()),
        Ok(l) if &l.config == current => Outcome::Unchanged,
        Ok(l) => Outcome::Apply(Box::new(l.config), l.warnings),
    }
}

pub struct Reloader {
    state: Shared,
    handle: ServiceHandle,
    toast: Rc<dyn Fn(&str)>,
    /// Called after a new config was applied, to update widgets that read it once.
    applied: Rc<dyn Fn()>,
    last_problem: RefCell<Option<String>>,
    pending: std::cell::Cell<bool>,
}

impl Reloader {
    pub fn new(state: Shared, handle: ServiceHandle, toast: Rc<dyn Fn(&str)>, applied: Rc<dyn Fn()>) -> Rc<Self> {
        Rc::new(Reloader {
            state,
            handle,
            toast,
            applied,
            last_problem: RefCell::default(),
            pending: Default::default(),
        })
    }

    /// Re-read everything now (also called right after the settings window wrote an override).
    pub fn reload(&self) {
        let paths = self.state.borrow().paths.clone();
        let outcome = decide(&self.state.borrow().config, config::load(&paths));
        let mut problem = None;
        match outcome {
            Outcome::Unchanged => {}
            Outcome::Failed(e) => {
                tracing::warn!("config reload failed: {e}");
                problem = Some(format!("Settings not reloaded, keeping the old ones: {e}"));
            }
            Outcome::Apply(cfg, warnings) => {
                tracing::info!("config reloaded");
                self.handle.config_changed(&cfg);
                self.state.borrow_mut().config = *cfg;
                if let Some(w) = warnings.first() {
                    problem = Some(w.clone());
                }
            }
        }
        if let Err(e) = apply_theme(&mut self.state.borrow_mut()) {
            problem = Some(format!("Theme error, using default: {e}"));
        }
        (self.applied)();
        // The same problem is shown once, not on every file event.
        if *self.last_problem.borrow() != problem {
            if let Some(p) = &problem {
                (self.toast)(p);
            }
            *self.last_problem.borrow_mut() = problem;
        }
    }

    fn schedule(self: &Rc<Self>) {
        if self.pending.replace(true) {
            return;
        }
        let this = self.clone();
        gtk::glib::timeout_add_local_once(Duration::from_millis(300), move || {
            this.pending.set(false);
            this.reload();
        });
    }

    /// Start watching. Keep the returned monitors alive as long as the window.
    pub fn watch(self: &Rc<Self>) -> Vec<gio::FileMonitor> {
        let paths = self.state.borrow().paths.clone();
        let mut dirs: Vec<PathBuf> = vec![
            paths.config_dir.clone(),
            paths.overrides_dir(),
            paths.user_themes_dir(),
            paths.duplicated_themes_dir(),
        ];
        // A symlinked config file (dotfiles repo): editors replace the target, not the link.
        for f in [paths.config_file(), paths.config_dir.clone()] {
            if let Ok(real) = std::fs::canonicalize(&f) {
                dirs.push(if real.is_dir() {
                    real
                } else {
                    real.parent().map(Into::into).unwrap_or(real)
                });
            }
        }
        dirs.sort();
        dirs.dedup();
        dirs.into_iter()
            .filter(|d| d.is_dir())
            .filter_map(|d| {
                let m = gio::File::for_path(&d)
                    .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
                    .inspect_err(|e| tracing::warn!(dir = %d.display(), "cannot watch: {e}"))
                    .ok()?;
                let this = self.clone();
                m.connect_changed(move |_, _, _, _| this.schedule());
                Some(m)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(c: Config) -> Result<LoadedConfig, ConfigError> {
        Ok(LoadedConfig {
            config: c,
            warnings: vec![],
            notices: vec![],
        })
    }

    #[test]
    fn broken_files_keep_the_old_settings() {
        let old = Config::default();
        let err = ConfigError::Invalid("bad".into());
        assert!(matches!(decide(&old, Err(err)), Outcome::Failed(m) if m.contains("bad")));
    }

    #[test]
    fn only_real_changes_are_applied() {
        let old = Config::default();
        assert_eq!(decide(&old, loaded(old.clone())), Outcome::Unchanged);
        let mut new = old.clone();
        new.interface.show_spectrum = !new.interface.show_spectrum;
        assert!(matches!(decide(&old, loaded(new)), Outcome::Apply(..)));
    }
}
