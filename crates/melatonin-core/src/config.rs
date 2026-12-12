//! Layered TOML configuration (spec §17).
//!
//! Precedence: built-in defaults < `~/.config/melatonin/config.toml` < `overrides/config.toml`.
//! Tables are deep-merged; any non-table value (including arrays) in a higher layer
//! REPLACES the lower one. The settings GUI only ever writes the override file, through
//! [`write_override`], which uses `toml_edit` so comments and ordering survive.
//!
//! `default_config.toml` (embedded) is the single documented source of defaults, printed
//! by `melatonin --print-default-config`. A unit test guarantees it matches `Config::default()`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs_safety::AppFs;
use crate::paths::AppPaths;
pub use crate::profile::Profile;

pub const DEFAULT_CONFIG_TOML: &str = include_str!("../default_config.toml");

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub library: LibraryConfig,
    pub playlists: PlaylistsConfig,
    pub playback: PlaybackConfig,
    pub interface: InterfaceConfig,
    pub lyrics: LyricsConfig,
    pub spectrum: SpectrumConfig,
    pub tag_editor: TagEditorConfig,
    pub verification: VerificationConfig,
    /// Named sets of music folders, each with a metadata profile (docs/TAGGING_PLAN.md D7). Empty:
    /// `library.roots` is used as one library called "Library".
    pub libraries: Vec<LibraryDef>,
    /// Metadata profiles by name. `default` exists even when not listed here.
    pub profiles: BTreeMap<String, Profile>,
}

/// One library: music folders that share a metadata profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryDef {
    pub name: String,
    pub roots: Vec<PathBuf>,
    /// Name of a profile in `[profiles]` (or `default`).
    pub profile: String,
    /// Extra playlist folders of this library (never created automatically).
    pub playlist_dirs: Vec<PathBuf>,
    /// Extra lyrics folders of this library (never created automatically).
    pub lyrics_dirs: Vec<PathBuf>,
    /// Sub-folders that use another profile (the longest matching folder wins).
    pub folder_profiles: BTreeMap<PathBuf, String>,
}

impl Default for LibraryDef {
    fn default() -> Self {
        Self {
            name: "Library".into(),
            roots: vec![],
            profile: DEFAULT_PROFILE.into(),
            playlist_dirs: vec![],
            lyrics_dirs: vec![],
            folder_profiles: BTreeMap::new(),
        }
    }
}

pub const DEFAULT_PROFILE: &str = "default";

impl Config {
    /// The libraries: `libraries`, or one synthesised from `library.roots`.
    pub fn libraries_resolved(&self) -> Vec<LibraryDef> {
        if self.libraries.is_empty() {
            vec![LibraryDef {
                roots: self.library.roots.clone(),
                ..LibraryDef::default()
            }]
        } else {
            self.libraries.clone()
        }
    }

    /// Every music folder of every library, `~` expanded, without duplicates.
    pub fn all_roots(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for lib in self.libraries_resolved() {
            for r in lib.roots {
                let r = expand_tilde(&r);
                if !out.contains(&r) {
                    out.push(r);
                }
            }
        }
        out
    }

    /// The lyrics folders of the library that holds `track`, `~` expanded.
    pub fn lyrics_dirs_for(&self, track: &Path) -> Vec<PathBuf> {
        self.libraries_resolved()
            .into_iter()
            .filter(|l| l.roots.iter().any(|r| track.starts_with(expand_tilde(r))))
            .flat_map(|l| l.lyrics_dirs)
            .map(|d| expand_tilde(&d))
            .collect()
    }

    /// Every library's extra playlist folders, `~` expanded.
    pub fn library_playlist_dirs(&self) -> Vec<PathBuf> {
        self.libraries_resolved()
            .into_iter()
            .flat_map(|l| l.playlist_dirs)
            .map(|d| expand_tilde(&d))
            .collect()
    }

    /// The profile called `name`; an unknown name gives the `default` profile.
    pub fn profile_named(&self, name: &str) -> Profile {
        self.profiles
            .get(name)
            .or_else(|| self.profiles.get(DEFAULT_PROFILE))
            .cloned()
            .unwrap_or_default()
    }

    /// Name of the profile for a file: the longest matching `folder_profiles` entry of its library,
    /// else the library's profile, else `default`. An unknown name falls back to `default`.
    pub fn profile_name_for(&self, path: &Path) -> String {
        let mut best: Option<(usize, String)> = None;
        let mut library_profile: Option<String> = None;
        for lib in self.libraries_resolved() {
            let roots: Vec<PathBuf> = lib.roots.iter().map(|r| expand_tilde(r)).collect();
            let Some(root_len) = roots
                .iter()
                .filter(|r| path.starts_with(r))
                .map(|r| r.as_os_str().len())
                .max()
            else {
                continue;
            };
            if library_profile.is_none() {
                library_profile = Some(lib.profile.clone());
            }
            for (dir, profile) in &lib.folder_profiles {
                let dir = expand_tilde(dir);
                if path.starts_with(&dir) {
                    let len = dir.as_os_str().len();
                    if best.as_ref().is_none_or(|(l, _)| len > *l) && len >= root_len.min(len) {
                        best = Some((len, profile.clone()));
                    }
                }
            }
        }
        let name = best
            .map(|(_, n)| n)
            .or(library_profile)
            .unwrap_or_else(|| DEFAULT_PROFILE.into());
        if name == DEFAULT_PROFILE || self.profiles.contains_key(&name) {
            name
        } else {
            DEFAULT_PROFILE.into()
        }
    }

    /// The profile for a file (see [`Self::profile_name_for`]).
    pub fn profile_for(&self, path: &Path) -> Profile {
        self.profile_named(&self.profile_name_for(path))
    }

    /// Profile names used by libraries that are not defined (they fall back to `default`).
    pub fn unknown_profiles(&self) -> Vec<String> {
        let mut out = Vec::new();
        for lib in self.libraries_resolved() {
            for n in std::iter::once(&lib.profile).chain(lib.folder_profiles.values()) {
                if n != DEFAULT_PROFILE && !self.profiles.contains_key(n) && !out.contains(n) {
                    out.push(n.clone());
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryConfig {
    pub roots: Vec<PathBuf>,
    pub exclude_names: Vec<String>,
    pub exclude_paths: Vec<PathBuf>,
    pub exclude_hidden: bool,
    pub playlist_dir_names: Vec<String>,
    pub watch: bool,
    pub network_rescan_minutes: u32,
    pub artist_split_separators: Vec<String>,
    pub compilation_artist: String,
    pub cover_names: Vec<String>,
    pub cover_extensions: Vec<String>,
}

/// Tag editor settings (docs/TAGGING_PLAN.md D3).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagEditorConfig {
    /// Give a saved file its old modification time. Off by default, so other programs notice the change.
    pub preserve_mtime: bool,
}

/// Audio integrity checks in the background (docs/TAGGING_PLAN.md D5, D6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerificationConfig {
    pub enabled: bool,
    /// Check each file again after this many days.
    pub interval_days: u32,
    /// Also check a file whose size or modification time changed.
    pub check_changed_files: bool,
    /// Wait while a library scan runs.
    pub pause_during_scan: bool,
    /// Pause between two files, to keep the disk and CPU free.
    pub delay_between_files_ms: u64,
}

impl Default for VerificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_days: 30,
            check_changed_files: true,
            pause_during_scan: true,
            delay_between_files_ms: 200,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistsConfig {
    /// Empty = `$XDG_DATA_HOME/melatonin/playlists`.
    pub managed_dir: PathBuf,
    pub extra_roots: Vec<PathBuf>,
    pub prefer_relative_paths: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplayGainMode {
    Off,
    Track,
    Album,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    pub resume_on_launch: bool,
    pub replaygain: ReplayGainMode,
    pub replaygain_preamp_db: f64,
    pub replaygain_fallback_db: f64,
    pub clipping_prevention: bool,
    pub bit_perfect: bool,
    pub exclusive: bool,
    pub previous_restarts_after_secs: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InterfaceConfig {
    pub theme: String,
    pub artist_separator: String,
    pub close_to_background: bool,
    pub tray_icon: bool,
    pub notifications: bool,
    pub show_spectrum: bool,
    pub spectrum_height: u32,
    pub now_playing_show_cover: bool,
    pub now_playing_show_title: bool,
    pub now_playing_show_tech: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricsConfig {
    pub enabled: bool,
    pub online: bool,
    pub providers: Vec<String>,
    pub prefer_synced: bool,
    pub timeout_secs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumWindow {
    Hann,
    BlackmanHarris,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumStyle {
    Musical,
    Solid,
}

/// Which colours the spectrum uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumColorScheme {
    /// The active theme's spectrum colours.
    Theme,
    /// The original plugin's colours (red to blue on black).
    Classic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpectrumConfig {
    pub colors: SpectrumColorScheme,
    pub fft_size: u32,
    pub window: SpectrumWindow,
    pub style: SpectrumStyle,
    pub note_min: i32,
    pub note_max: i32,
    pub pitch_hz: f64,
    pub transpose: i32,
    pub amp_min_db: f64,
    pub amp_max_db: f64,
    pub interpolate: bool,
    pub refresh_ms: u32,
    pub peaks: bool,
    pub peak_falloff: f64,
    pub peak_delay_ms: u32,
    /// Bars fall with gravity (the original's `enable_amp`). Off: bars follow the FFT every frame.
    pub bar_gravity: bool,
    pub bar_falloff: f64,
    pub bar_delay_ms: u32,
    pub gaps: bool,
    pub silence_timeout_ms: u32,
}

impl Default for LibraryConfig {
    fn default() -> Self {
        Self {
            roots: vec![],
            exclude_names: vec!["lost+found".into(), "@eaDir".into(), "$RECYCLE.BIN".into()],
            exclude_paths: vec![],
            exclude_hidden: true,
            playlist_dir_names: vec![
                "playlist".into(),
                "playlists".into(),
                "Playlist".into(),
                "Playlists".into(),
            ],
            watch: true,
            network_rescan_minutes: 30,
            artist_split_separators: vec![],
            compilation_artist: "Various Artists".into(),
            cover_names: vec!["cover".into(), "folder".into(), "front".into(), "album".into()],
            cover_extensions: vec![
                "jpg".into(),
                "jpeg".into(),
                "png".into(),
                "webp".into(),
                "avif".into(),
                "gif".into(),
                "bmp".into(),
            ],
        }
    }
}

impl Default for PlaylistsConfig {
    fn default() -> Self {
        Self {
            managed_dir: PathBuf::new(),
            extra_roots: vec![],
            prefer_relative_paths: true,
        }
    }
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            resume_on_launch: false,
            replaygain: ReplayGainMode::Album,
            replaygain_preamp_db: 0.0,
            replaygain_fallback_db: 0.0,
            clipping_prevention: true,
            bit_perfect: false,
            exclusive: false,
            previous_restarts_after_secs: 3.0,
        }
    }
}

impl Default for InterfaceConfig {
    fn default() -> Self {
        Self {
            theme: "spotify-dark".into(),
            artist_separator: ", ".into(),
            close_to_background: true,
            tray_icon: false,
            notifications: false,
            show_spectrum: true,
            spectrum_height: 96,
            now_playing_show_cover: true,
            now_playing_show_title: true,
            now_playing_show_tech: false,
        }
    }
}

impl Default for LyricsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            online: true,
            providers: vec!["lrclib".into(), "lrcmux".into(), "lyrics.ovh".into()],
            prefer_synced: true,
            timeout_secs: 8,
        }
    }
}

impl Default for SpectrumConfig {
    fn default() -> Self {
        // Defaults mirror ddb_musical_spectrum's config.c.
        Self {
            colors: SpectrumColorScheme::Theme,
            fft_size: 8192,
            window: SpectrumWindow::Hann,
            style: SpectrumStyle::Musical,
            note_min: 0,
            note_max: 125,
            pitch_hz: 440.0,
            transpose: 0,
            amp_min_db: -60.0,
            amp_max_db: 0.0,
            interpolate: false,
            refresh_ms: 25,
            peaks: true,
            peak_falloff: 50.0,
            peak_delay_ms: 500,
            bar_gravity: false,
            bar_falloff: 100.0,
            bar_delay_ms: 100,
            gaps: true,
            silence_timeout_ms: 3000,
        }
    }
}

impl Config {
    /// The managed playlist directory, with the default applied.
    pub fn managed_playlists_dir(&self, paths: &AppPaths) -> PathBuf {
        if self.playlists.managed_dir.as_os_str().is_empty() {
            paths.default_managed_playlists_dir()
        } else {
            expand_tilde(&self.playlists.managed_dir)
        }
    }
}

/// Expand a leading `~/` (config files are hand-written).
pub fn expand_tilde(p: &Path) -> PathBuf {
    if let Ok(rest) = p.strip_prefix("~")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    p.to_path_buf()
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("syntax error in {path}: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("invalid value in merged configuration: {0}")]
    Invalid(String),
    #[error(transparent)]
    Write(#[from] crate::fs_safety::SafetyError),
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    /// Human-readable warnings (unknown keys etc.), shown in the UI / log.
    pub warnings: Vec<String>,
}

/// Read and merge all layers. A missing file is not an error; a malformed one is
/// (callers should keep the previous good config and surface the error).
pub fn load(paths: &AppPaths) -> Result<LoadedConfig, ConfigError> {
    let mut merged: toml::Table = toml::from_str(DEFAULT_CONFIG_TOML).expect("embedded default config must parse");
    let default_table = merged.clone();
    let mut warnings = Vec::new();

    for file in [paths.config_file(), paths.override_config_file()] {
        if let Some(layer) = read_layer(&file)? {
            for unknown in unknown_keys(&default_table, &layer, "") {
                warnings.push(format!("{}: unknown key `{unknown}` (ignored)", file.display()));
            }
            deep_merge(&mut merged, layer);
        }
    }

    let config: Config = toml::Value::Table(merged)
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Invalid(e.to_string()))?;
    Ok(LoadedConfig { config, warnings })
}

fn read_layer(path: &Path) -> Result<Option<toml::Table>, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.into(),
                source,
            });
        }
    };
    toml::from_str(&text).map(Some).map_err(|e| ConfigError::Parse {
        path: path.into(),
        message: e.to_string(),
    })
}

/// Deep-merge `top` into `base`. Tables merge recursively; everything else replaces.
pub fn deep_merge(base: &mut toml::Table, top: toml::Table) {
    for (k, v) in top {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(t)) => deep_merge(b, t),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

fn unknown_keys(known: &toml::Table, layer: &toml::Table, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in layer {
        let full = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match (known.get(k), v) {
            (None, _) => out.push(full),
            (Some(toml::Value::Table(kt)), toml::Value::Table(vt)) => out.extend(unknown_keys(kt, vt, &full)),
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Writing overrides (settings GUI)
// ---------------------------------------------------------------------------

/// Set `section.key = value` in the override file, preserving formatting of the rest.
/// `value` is any `toml_edit::Value`, e.g. `toml_edit::value(true)`.
pub fn write_override(
    fs: &AppFs,
    paths: &AppPaths,
    key_path: &[&str],
    value: toml_edit::Item,
) -> Result<(), ConfigError> {
    assert!(!key_path.is_empty());
    let file = paths.override_config_file();
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            "# Settings changed in Melatonin's GUI. Same keys as config.toml; these win.\n".into()
        }
        Err(source) => return Err(ConfigError::Read { path: file, source }),
    };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| ConfigError::Parse {
        path: file.clone(),
        message: e.to_string(),
    })?;
    let mut table = doc.as_table_mut();
    for part in &key_path[..key_path.len() - 1] {
        let entry = table
            .entry(part)
            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
        table = entry
            .as_table_mut()
            .ok_or_else(|| ConfigError::Invalid(format!("override key `{part}` is not a table")))?;
    }
    table.insert(key_path[key_path.len() - 1], value);
    fs.create_dir_all(&paths.overrides_dir())?;
    fs.write_atomic(&file, doc.to_string().as_bytes())?;
    Ok(())
}

/// Remove a key from the override file (setting reverts to config.toml/default).
pub fn remove_override(fs: &AppFs, paths: &AppPaths, key_path: &[&str]) -> Result<(), ConfigError> {
    let file = paths.override_config_file();
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Ok(());
    };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| ConfigError::Parse {
        path: file.clone(),
        message: e.to_string(),
    })?;
    let mut table = doc.as_table_mut();
    for part in &key_path[..key_path.len() - 1] {
        match table.get_mut(part).and_then(|i| i.as_table_mut()) {
            Some(t) => table = t,
            None => return Ok(()),
        }
    }
    table.remove(key_path[key_path.len() - 1]);
    fs.write_atomic(&file, doc.to_string().as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Config {
        toml::from_str(s).unwrap()
    }

    #[test]
    fn the_old_config_with_only_roots_is_one_library() {
        let c = parse("[library]\nroots = [\"/m\"]\n");
        let libs = c.libraries_resolved();
        assert_eq!(libs.len(), 1);
        assert_eq!(
            (libs[0].name.as_str(), libs[0].profile.as_str()),
            ("Library", "default")
        );
        assert_eq!(c.all_roots(), [PathBuf::from("/m")]);
        assert_eq!(c.profile_name_for(Path::new("/m/a.flac")), "default");
    }

    #[test]
    fn libraries_and_nested_folder_profiles() {
        let c = parse(
            r#"
[profiles.classical.grouping]
untagged = "single"
[profiles.jazz]
[[libraries]]
name = "Main"
roots = ["/m"]
profile = "jazz"
folder_profiles = { "/m/Classical" = "classical", "/m/Classical/Odd" = "jazz" }
[[libraries]]
name = "Other"
roots = ["/o"]
"#,
        );
        assert_eq!(c.all_roots(), [PathBuf::from("/m"), PathBuf::from("/o")]);
        assert_eq!(c.profile_name_for(Path::new("/m/x/a.flac")), "jazz");
        assert_eq!(c.profile_name_for(Path::new("/m/Classical/a.flac")), "classical");
        assert_eq!(
            c.profile_name_for(Path::new("/m/Classical/Odd/a.flac")),
            "jazz",
            "the longest folder wins"
        );
        assert_eq!(c.profile_name_for(Path::new("/o/a.flac")), "default");
        assert_eq!(c.profile_name_for(Path::new("/elsewhere/a.flac")), "default");
        assert_eq!(
            c.profile_for(Path::new("/m/Classical/a.flac")).grouping.untagged,
            crate::profile::UntaggedMode::Single
        );
    }

    #[test]
    fn an_unknown_profile_falls_back_to_default_and_is_reported() {
        let c = parse("[[libraries]]\nroots = [\"/m\"]\nprofile = \"nope\"\n");
        assert_eq!(c.profile_name_for(Path::new("/m/a.flac")), "default");
        assert_eq!(c.unknown_profiles(), ["nope"]);
    }

    #[test]
    fn embedded_default_matches_struct_default() {
        let parsed: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        assert_eq!(parsed, Config::default());
    }

    #[test]
    fn embedded_default_documents_every_key() {
        // Every key Serde would emit must appear in the documented default file.
        let emitted = toml::Table::try_from(Config::default()).unwrap();
        let documented: toml::Table = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        fn check(a: &toml::Table, b: &toml::Table, p: &str) {
            for (k, v) in a {
                let full = format!("{p}.{k}");
                let other = b
                    .get(k)
                    .unwrap_or_else(|| panic!("{full} missing from default_config.toml"));
                if let (toml::Value::Table(x), toml::Value::Table(y)) = (v, other) {
                    check(x, y, &full);
                }
            }
        }
        check(&emitted, &documented, "");
    }

    #[test]
    fn layers_merge_with_overrides_winning() {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(
            paths.config_file(),
            "[interface]\ntheme = \"gruvbox-dark\"\nartist_separator = \" / \"\n[bogus]\nx=1\n",
        )
        .unwrap();
        let fs = AppFs::new(&paths);
        write_override(&fs, &paths, &["interface", "theme"], toml_edit::value("purple-dark")).unwrap();

        let loaded = load(&paths).unwrap();
        assert_eq!(loaded.config.interface.theme, "purple-dark");
        assert_eq!(loaded.config.interface.artist_separator, " / ");
        assert_eq!(loaded.config.playback, PlaybackConfig::default());
        assert!(loaded.warnings.iter().any(|w| w.contains("bogus")));
        // The user's config file was not touched.
        assert!(
            std::fs::read_to_string(paths.config_file())
                .unwrap()
                .contains("gruvbox")
        );

        remove_override(&fs, &paths, &["interface", "theme"]).unwrap();
        assert_eq!(load(&paths).unwrap().config.interface.theme, "gruvbox-dark");
    }

    #[test]
    fn malformed_config_is_an_error_not_a_panic() {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(paths.config_file(), "[library\nroots=").unwrap();
        assert!(matches!(load(&paths), Err(ConfigError::Parse { .. })));
        std::fs::write(paths.config_file(), "[playback]\nreplaygain = \"loud\"\n").unwrap();
        assert!(matches!(load(&paths), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn missing_files_give_defaults_and_create_nothing() {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        assert_eq!(load(&paths).unwrap().config, Config::default());
        assert!(!paths.config_dir.exists());
    }
}
