//! XDG path resolution (spec §17).
//!
//! * `config_dir` (`$XDG_CONFIG_HOME/melatonin`) belongs to the USER. Melatonin
//!   only ever reads from it. Nothing in this crate creates it.
//! * `data_dir` (`$XDG_DATA_HOME/melatonin`) holds everything the program writes
//!   and wants to keep.
//! * `cache_dir` (`$XDG_CACHE_HOME/melatonin`) holds regenerable data.

use std::path::{Path, PathBuf};

pub const APP_DIR_NAME: &str = "melatonin";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    /// `~/.config/melatonin` — read-only for the program.
    pub config_dir: PathBuf,
    /// `~/.local/share/melatonin`
    pub data_dir: PathBuf,
    /// `~/.cache/melatonin`
    pub cache_dir: PathBuf,
}

impl AppPaths {
    /// Resolve from the process environment.
    pub fn from_env() -> Self {
        Self::resolve(|k| std::env::var_os(k).map(PathBuf::from))
    }

    /// Resolve using a custom env lookup (used by tests).
    pub fn resolve(env: impl Fn(&str) -> Option<PathBuf>) -> Self {
        let home = env("HOME").unwrap_or_else(|| PathBuf::from("/"));
        // Per the XDG spec, relative paths in XDG_* vars are invalid and must be ignored.
        let xdg = |var: &str, fallback: &str| {
            env(var)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
        };
        Self {
            config_dir: xdg("XDG_CONFIG_HOME", ".config").join(APP_DIR_NAME),
            data_dir: xdg("XDG_DATA_HOME", ".local/share").join(APP_DIR_NAME),
            cache_dir: xdg("XDG_CACHE_HOME", ".cache").join(APP_DIR_NAME),
        }
    }

    /// All paths rooted at one directory (tests, `--portable`-style runs).
    pub fn rooted_at(root: &Path) -> Self {
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
        }
    }

    // ---- user-owned (read only) ----
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }
    pub fn user_themes_dir(&self) -> PathBuf {
        self.config_dir.join("themes")
    }

    // ---- program-owned data ----
    pub fn overrides_dir(&self) -> PathBuf {
        self.data_dir.join("overrides")
    }
    /// Same file name as the user config, inside `overrides/` (spec §17).
    pub fn override_config_file(&self) -> PathBuf {
        self.overrides_dir().join("config.toml")
    }
    pub fn playlist_overrides_dir(&self) -> PathBuf {
        self.data_dir.join("playlist-overrides")
    }
    pub fn default_managed_playlists_dir(&self) -> PathBuf {
        self.data_dir.join("playlists")
    }
    pub fn duplicated_themes_dir(&self) -> PathBuf {
        self.data_dir.join("themes")
    }
    /// User-chosen artwork overrides (copied images) live here.
    pub fn artwork_overrides_dir(&self) -> PathBuf {
        self.data_dir.join("artwork-overrides")
    }
    /// User-set lyric overrides (`.lrc` / `.txt`) live here.
    pub fn lyric_overrides_dir(&self) -> PathBuf {
        self.data_dir.join("lyric-overrides")
    }
    pub fn database_file(&self) -> PathBuf {
        self.data_dir.join("melatonin.sqlite3")
    }

    // ---- cache ----
    pub fn lyrics_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("lyrics")
    }
    pub fn artwork_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("artwork")
    }
    pub fn waveform_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("waveforms")
    }
    pub fn log_dir(&self) -> PathBuf {
        self.cache_dir.join("logs")
    }

    /// Human-readable listing for `melatonin --paths`.
    pub fn describe(&self, managed_playlists: &Path) -> String {
        let rows: [(&str, PathBuf); 14] = [
            ("config dir (read-only)", self.config_dir.clone()),
            ("config file", self.config_file()),
            ("user themes", self.user_themes_dir()),
            ("data dir", self.data_dir.clone()),
            ("config overrides", self.override_config_file()),
            ("managed playlists", managed_playlists.to_path_buf()),
            ("playlist overrides", self.playlist_overrides_dir()),
            ("duplicated themes", self.duplicated_themes_dir()),
            ("artwork overrides", self.artwork_overrides_dir()),
            ("lyric overrides", self.lyric_overrides_dir()),
            ("database", self.database_file()),
            ("cache dir", self.cache_dir.clone()),
            ("waveform cache", self.waveform_cache_dir()),
            ("logs", self.log_dir()),
        ];
        let w = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
        rows.iter()
            .map(|(k, v)| format!("{k:<w$}  {}\n", v.display()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honours_xdg_and_ignores_relative() {
        let p = AppPaths::resolve(|k| match k {
            "HOME" => Some("/home/u".into()),
            "XDG_CONFIG_HOME" => Some("/cfg".into()),
            "XDG_DATA_HOME" => Some("relative/not/allowed".into()),
            _ => None,
        });
        assert_eq!(p.config_dir, PathBuf::from("/cfg/melatonin"));
        assert_eq!(p.data_dir, PathBuf::from("/home/u/.local/share/melatonin"));
        assert_eq!(p.cache_dir, PathBuf::from("/home/u/.cache/melatonin"));
    }
}
