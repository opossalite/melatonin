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

    /// The profile called `name`; an unknown name gives the `default` profile. With no `[profiles.default]` in
    /// the config, the built-in default applies, except that the old global `library.artist_split_separators`
    /// (deprecated) still sets its split list.
    pub fn profile_named(&self, name: &str) -> Profile {
        if let Some(p) = self.profiles.get(name).or_else(|| self.profiles.get(DEFAULT_PROFILE)) {
            return p.clone();
        }
        let mut p = Profile::default();
        if !self.library.artist_split_separators.is_empty() {
            p.split_separators = self.library.artist_split_separators.clone();
        }
        p
    }

    /// The separators that split one tag value into several, per folder (see [`SplitRules`]).
    pub fn split_rules(&self) -> SplitRules {
        let mut folders: Vec<(PathBuf, Vec<String>)> = Vec::new();
        for lib in self.libraries_resolved() {
            let own = self.profile_named(&lib.profile).split_separators;
            for r in &lib.roots {
                folders.push((expand_tilde(r), own.clone()));
            }
            for (dir, name) in &lib.folder_profiles {
                folders.push((expand_tilde(dir), self.profile_named(name).split_separators));
            }
        }
        // The longest folder is checked first, so a sub-folder profile beats its library's.
        folders.sort_by_key(|(p, _)| std::cmp::Reverse(p.as_os_str().len()));
        SplitRules {
            default: self.profile_named(DEFAULT_PROFILE).split_separators,
            folders,
        }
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

    /// The libraries and folders that use profile `name`, for the profile editor ("Used by …").
    pub fn profile_users(&self, name: &str) -> Vec<String> {
        let mut out = Vec::new();
        for lib in self.libraries_resolved() {
            if lib.profile == name {
                out.push(format!("Library “{}”", lib.name));
            }
            for (dir, p) in &lib.folder_profiles {
                if p == name {
                    out.push(format!("Folder {} (in “{}”)", dir.display(), lib.name));
                }
            }
        }
        out
    }

    /// The libraries with every use of profile `old` changed to `new` (renaming a profile).
    pub fn libraries_renaming_profile(&self, old: &str, new: &str) -> Vec<LibraryDef> {
        let mut libs = self.libraries_resolved();
        for lib in &mut libs {
            if lib.profile == old {
                lib.profile = new.to_owned();
            }
            for p in lib.folder_profiles.values_mut() {
                if p == old {
                    *p = new.to_owned();
                }
            }
        }
        libs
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

/// The split separators of every folder with its own profile; the scanner asks it per file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitRules {
    /// For files outside every library.
    pub default: Vec<String>,
    /// (folder, separators), longest folder first.
    pub folders: Vec<(PathBuf, Vec<String>)>,
}

impl SplitRules {
    pub fn for_path(&self, path: &Path) -> &[String] {
        self.folders
            .iter()
            .find(|(dir, _)| path.starts_with(dir))
            .map_or(self.default.as_slice(), |(_, s)| s.as_slice())
    }

    /// The folders (library roots and sub-folders with their own profile, from either set of rules) whose
    /// files are split differently by `self` and `other`: the files under them have to be read again.
    pub fn changed_folders(&self, other: &SplitRules) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for (dir, _) in self.folders.iter().chain(other.folders.iter()) {
            if self.for_path(dir) != other.for_path(dir) && !out.contains(dir) {
                out.push(dir.clone());
            }
        }
        out
    }

    /// The rules to remember as applied after a scan with `self` in which the roots in `not_scanned` were
    /// skipped (unplugged, failed). Those roots keep the rules `before` applied to them, so the next scan
    /// still finds them changed and reads their files again.
    pub fn applied_after_scan(&self, before: &SplitRules, not_scanned: &[PathBuf]) -> SplitRules {
        let skipped = |p: &Path| not_scanned.iter().any(|r| p.starts_with(r));
        let mut folders: Vec<(PathBuf, Vec<String>)> =
            self.folders.iter().filter(|(d, _)| !skipped(d)).cloned().collect();
        folders.extend(before.folders.iter().filter(|(d, _)| skipped(d)).cloned());
        for root in not_scanned {
            if !folders.iter().any(|(d, _)| d == root) {
                folders.push((root.clone(), before.for_path(root).to_vec()));
            }
        }
        // Longest folder first, as `for_path` expects.
        folders.sort_by(|a, b| {
            b.0.components()
                .count()
                .cmp(&a.0.components().count())
                .then(a.0.cmp(&b.0))
        });
        SplitRules {
            default: self.default.clone(),
            folders,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryConfig {
    pub roots: Vec<PathBuf>,
    pub exclude_names: Vec<String>,
    pub exclude_paths: Vec<PathBuf>,
    /// Scan and show files and folders whose names start with ".". Default off.
    pub show_hidden: bool,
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
    /// Short fade (ms) on pause, stop, seek and when a track is started by hand; 0 = off.
    pub fade_ms: u32,
    /// Length of the fallback (pulsesink) output's buffer in ms; 0 = the sink's default (200 ms). 50 was measured on
    /// the user's DAC (2026-12-16): pause silent in ~60 ms, no dropouts. The native PipeWire output ignores it.
    pub output_buffer_ms: u32,
    /// After a pause or stop (and at launch), keep the output device awake with a silent stream for this many
    /// seconds, so it does not sleep and drop the start of the next sound (a pop). The PipeWire output keeps its own
    /// stream open that long; the fallback output plays a silent stream. 0 = off.
    pub keep_device_awake_secs: u32,
    pub previous_restarts_after_secs: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InterfaceConfig {
    pub theme: String,
    pub artist_separator: String,
    pub tray_icon: bool,
    pub notifications: bool,
    pub show_spectrum: bool,
    pub now_playing_show_cover: bool,
    pub now_playing_show_title: bool,
    pub now_playing_show_tech: bool,
    /// Album and playlist cards open on one click (true) or on a double-click / a click on the selected card.
    pub single_click_opens: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricsConfig {
    pub enabled: bool,
    pub online: bool,
    pub providers: Vec<String>,
    pub prefer_synced: bool,
    pub timeout_secs: u32,
    /// Extension of saved plain (unsynchronized) lyrics: "txt" or "lrc" (an LRC file without time stamps).
    pub plain_extension: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumWindow {
    Hann,
    BlackmanHarris,
    None,
}

/// How many bars the musical style draws per note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumDensity {
    /// One per note, two when one would be too wide (wide windows).
    Auto,
    /// Always one bar per note.
    Single,
    /// Always two bars per note.
    Double,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumStyle {
    Musical,
    Solid,
}

/// How the bars (musical style) or the curve (solid style) are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumDraw {
    /// Filled bars, or a filled area under the curve.
    Fill,
    /// Only the outline of the bars, or a line along the curve.
    Outline,
    /// Bars made of thin horizontal lines, like an LED meter.
    Led,
}

/// Which colors the spectrum uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumColorScheme {
    /// The active theme's spectrum colors.
    Theme,
    /// The original plugin's colors (red to blue on black).
    Classic,
    /// The colors in `[spectrum.custom_colors]`.
    Custom,
}

/// The spectrum's own colors, used when `spectrum.colors = "custom"`. Starts as the classic palette.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpectrumCustomColors {
    pub background: crate::theme::Color,
    /// Bottom to top.
    pub gradient: Vec<crate::theme::Color>,
    pub peak: crate::theme::Color,
    pub grid: crate::theme::Color,
    pub labels: crate::theme::Color,
}

impl Default for SpectrumCustomColors {
    fn default() -> Self {
        let c = |s: &str| crate::theme::Color::parse(s).expect("valid built-in color");
        Self {
            background: c("#000000"),
            gradient: ["#002064", "#0094a0", "#80ff78", "#ffff00", "#ff8000", "#ff0000"]
                .iter()
                .map(|s| c(s))
                .collect(),
            peak: c("#a40000"),
            grid: c("#555555"),
            labels: c("#ffffff"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpectrumConfig {
    /// Height of the spectrum above the playback bar, in pixels.
    pub height: u32,
    pub colors: SpectrumColorScheme,
    pub custom_colors: SpectrumCustomColors,
    pub fft_size: u32,
    pub window: SpectrumWindow,
    pub style: SpectrumStyle,
    /// Bars per note (musical style): one, two, or two once one bar per note would be wider than
    /// `spectrum::DOUBLE_ABOVE_PX` (wide windows).
    pub density: SpectrumDensity,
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
    /// Horizontal lines every 10 dB behind the bars.
    pub grid: bool,
    /// Show the frequency, note and level under the mouse pointer.
    pub hover: bool,
    /// Width of each bar as a percentage of the room it has (1 to 100). 100 = the bars touch. The window's size
    /// changes the room, so a percentage, not pixels, keeps the look.
    pub bar_width_percent: u32,
    pub draw: SpectrumDraw,
    /// Shade the columns of the white piano keys.
    pub white_keys: bool,
    /// Shade the columns of the black piano keys.
    pub black_keys: bool,
    /// A vertical line at every C.
    pub octave_grid: bool,
    /// While the pointer is over the spectrum, lines at the octaves of the note under it.
    pub hover_octaves: bool,
    /// Note names under the bars.
    pub note_labels: bool,
    /// Level labels (dB) on the left and right edge, next to the lines every 10 dB.
    pub labels_left: bool,
    pub labels_right: bool,
    /// Peak markers in the peak color. Off: they take the bar gradient's color at their height.
    pub peak_color: bool,
    pub silence_timeout_ms: u32,
}

impl Default for LibraryConfig {
    fn default() -> Self {
        Self {
            roots: vec![],
            exclude_names: vec!["lost+found".into(), "@eaDir".into(), "$RECYCLE.BIN".into()],
            exclude_paths: vec![],
            show_hidden: false,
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
            fade_ms: 15,
            output_buffer_ms: 50,
            keep_device_awake_secs: 60,
            previous_restarts_after_secs: 3.0,
        }
    }
}

impl Default for InterfaceConfig {
    fn default() -> Self {
        Self {
            theme: "spotify-dark".into(),
            artist_separator: ", ".into(),
            tray_icon: false,
            notifications: false,
            show_spectrum: true,
            now_playing_show_cover: true,
            now_playing_show_title: true,
            now_playing_show_tech: false,
            single_click_opens: false,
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
            plain_extension: "txt".into(),
        }
    }
}

impl Default for SpectrumConfig {
    fn default() -> Self {
        // Defaults mirror ddb_musical_spectrum's config.c.
        Self {
            height: 96,
            colors: SpectrumColorScheme::Theme,
            custom_colors: SpectrumCustomColors::default(),
            fft_size: 8192,
            window: SpectrumWindow::Hann,
            style: SpectrumStyle::Musical,
            density: SpectrumDensity::Auto,
            note_min: 0,
            note_max: 125,
            pitch_hz: 440.0,
            transpose: 0,
            amp_min_db: -60.0,
            amp_max_db: 0.0,
            interpolate: true,
            refresh_ms: 25,
            peaks: true,
            peak_falloff: 50.0,
            peak_delay_ms: 500,
            bar_gravity: false,
            bar_falloff: 100.0,
            bar_delay_ms: 100,
            grid: true,
            hover: true,
            bar_width_percent: 80,
            draw: SpectrumDraw::Fill,
            white_keys: false,
            black_keys: false,
            octave_grid: false,
            hover_octaves: true,
            note_labels: false,
            labels_left: false,
            labels_right: false,
            peak_color: true,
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

/// A problem found in a settings file while loading, listed in Settings → Advanced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigNotice {
    /// A key Melatonin does not know (a typo, or left over from an older version). It is ignored.
    Unknown { file: PathBuf, key: String },
    /// A key with an old name or place (still honored this run); `new` is `None` when the option was removed.
    Renamed {
        file: PathBuf,
        old: String,
        new: Option<String>,
    },
}

impl ConfigNotice {
    pub fn file(&self) -> &Path {
        match self {
            ConfigNotice::Unknown { file, .. } | ConfigNotice::Renamed { file, .. } => file,
        }
    }

    /// One plain-language line, without the file name.
    pub fn describe(&self) -> String {
        match self {
            ConfigNotice::Unknown { key, .. } => format!("`{key}` is not a Melatonin setting and is ignored"),
            ConfigNotice::Renamed {
                old, new: Some(new), ..
            } => format!("`{old}` is now called `{new}`"),
            ConfigNotice::Renamed { old, new: None, .. } => format!("`{old}` was removed and does nothing"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    /// Human-readable warnings (unknown keys etc.), shown in the UI / log.
    pub warnings: Vec<String>,
    /// The same problems, structured, for Settings → Advanced.
    pub notices: Vec<ConfigNotice>,
}

/// Read and merge all layers. A missing file is not an error; a malformed one is
/// (callers should keep the previous good config and surface the error).
pub fn load(paths: &AppPaths) -> Result<LoadedConfig, ConfigError> {
    let mut merged: toml::Table = toml::from_str(DEFAULT_CONFIG_TOML).expect("embedded default config must parse");
    let default_table = merged.clone();
    let mut warnings = Vec::new();
    let mut notices = Vec::new();

    for file in [paths.config_file(), paths.override_config_file()] {
        if let Some((layer, applied)) = read_layer(&file)? {
            for a in applied {
                notices.push(ConfigNotice::Renamed {
                    file: file.clone(),
                    old: a.from,
                    new: a.to,
                });
            }
            for unknown in unknown_keys(&default_table, &layer, "") {
                warnings.push(format!("{}: unknown key `{unknown}` (ignored)", file.display()));
                notices.push(ConfigNotice::Unknown {
                    file: file.clone(),
                    key: unknown,
                });
            }
            drop_replaced_profiles(&mut merged, &layer);
            deep_merge(&mut merged, layer);
        }
    }
    drop_deleted_profiles(&mut merged);

    let config: Config = toml::Value::Table(merged)
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Invalid(e.to_string()))?;
    Ok(LoadedConfig {
        config,
        warnings,
        notices,
    })
}

/// Marks a `[profiles.<name>]` table that is the whole profile: an earlier layer's table of that name is dropped
/// instead of merged into it (the settings page writes profiles this way).
pub const PROFILE_REPLACE_KEY: &str = "replace";

/// Before `layer` is merged: drop the profiles it replaces whole.
fn drop_replaced_profiles(merged: &mut toml::Table, layer: &toml::Table) {
    let Some(toml::Value::Table(new)) = layer.get("profiles") else {
        return;
    };
    if let Some(toml::Value::Table(old)) = merged.get_mut("profiles") {
        for (name, p) in new {
            if p.get(PROFILE_REPLACE_KEY).and_then(toml::Value::as_bool) == Some(true) {
                old.remove(name);
            }
        }
    }
}

/// A profile defined in `config.toml` cannot be removed by the override file, which only adds and replaces.
/// The settings page marks it with `deleted = true` in the override instead, and it is dropped here.
fn drop_deleted_profiles(merged: &mut toml::Table) {
    if let Some(toml::Value::Table(profiles)) = merged.get_mut("profiles") {
        profiles.retain(|_, p| p.get("deleted").and_then(toml::Value::as_bool) != Some(true));
        for (_, p) in profiles.iter_mut() {
            if let toml::Value::Table(t) = p {
                t.remove(PROFILE_REPLACE_KEY);
            }
        }
    }
}

/// One file's table, with old key names already migrated in memory (`config_migrate`), and what was migrated.
fn read_layer(path: &Path) -> Result<Option<(toml::Table, Vec<crate::config_migrate::Applied>)>, ConfigError> {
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
    let (text, applied) = crate::config_migrate::migrate_text(&text);
    toml::from_str(&text)
        .map(|t| Some((t, applied)))
        .map_err(|e| ConfigError::Parse {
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
        // `[profiles.<name>]` and `[profiles.<name>.fields.<name>]` have free-form names.
        if prefix == "profiles" || prefix.ends_with(".fields") {
            continue;
        }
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
    fn a_profile_marked_deleted_in_the_override_is_dropped() {
        let mut merged: toml::Table = toml::from_str(
            "[profiles.classical]\nsplit_separators = [\";\"]\n[profiles.jazz]\nsplit_separators = []\n",
        )
        .unwrap();
        let over: toml::Table = toml::from_str("[profiles.classical]\ndeleted = true\n").unwrap();
        deep_merge(&mut merged, over);
        drop_deleted_profiles(&mut merged);
        let c: Config = toml::Value::Table(merged).try_into().unwrap();
        assert!(!c.profiles.contains_key("classical"));
        assert!(c.profiles.contains_key("jazz"));
    }

    /// Regression: a custom field removed in the settings came back, because the override's profile table was
    /// merged into config.toml's instead of replacing it.
    #[test]
    fn a_profile_written_by_the_settings_replaces_the_config_file_one() {
        let mut merged: toml::Table = toml::from_str(
            "[profiles.classical]\nsplit_separators = [\";\"]\n[profiles.classical.fields.mood]\nvorbis = \"MOOD\"\n",
        )
        .unwrap();
        let written = crate::profile::Profile {
            split_separators: vec!["/".into()],
            ..Default::default()
        };
        let mut over = toml_edit::DocumentMut::new();
        over["profiles"] = toml_edit::Item::Table(toml_edit::Table::new());
        over["profiles"]["classical"] = written.to_toml_item();
        let layer: toml::Table = toml::from_str(&over.to_string()).unwrap();
        drop_replaced_profiles(&mut merged, &layer);
        deep_merge(&mut merged, layer);
        drop_deleted_profiles(&mut merged);
        let c: Config = toml::Value::Table(merged).try_into().unwrap();
        assert_eq!(c.profiles["classical"], written, "no field comes back from config.toml");
        // A table without the marker (written by hand) still merges key by key.
        let mut merged: toml::Table =
            toml::from_str("[profiles.jazz]\nsplit_separators = [\";\"]\neditor_fields = [\"title\"]\n").unwrap();
        let layer: toml::Table = toml::from_str("[profiles.jazz]\nsplit_separators = [\"/\"]\n").unwrap();
        drop_replaced_profiles(&mut merged, &layer);
        deep_merge(&mut merged, layer);
        let c: Config = toml::Value::Table(merged).try_into().unwrap();
        assert_eq!(c.profiles["jazz"].editor_fields, ["title"]);
    }

    /// Regression: a root that was unplugged during the scan after a separator change was remembered as read
    /// with the new separators, so its files were never read again.
    #[test]
    fn a_root_that_was_not_scanned_keeps_its_old_split_rules() {
        let semi = vec![";".to_string()];
        let before = SplitRules {
            default: vec![],
            folders: vec![(PathBuf::from("/a"), vec![]), (PathBuf::from("/b"), vec![])],
        };
        let current = SplitRules {
            default: vec![],
            folders: vec![(PathBuf::from("/a"), semi.clone()), (PathBuf::from("/b"), semi.clone())],
        };
        let stored = current.applied_after_scan(&before, &[PathBuf::from("/b")]);
        assert_eq!(stored.for_path(Path::new("/a/x.flac")), semi.as_slice());
        assert_eq!(stored.for_path(Path::new("/b/x.flac")), &[] as &[String]);
        // The next scan with the drive back finds /b changed, and only /b.
        assert_eq!(stored.changed_folders(&current), vec![PathBuf::from("/b")]);
        // All scanned: the current rules.
        assert_eq!(
            current.applied_after_scan(&before, &[]).changed_folders(&current),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn profile_and_field_names_are_not_unknown_keys() {
        let known: toml::Table = toml::from_str("[profiles]\n[library]\nroots = []\n").unwrap();
        let layer: toml::Table =
            toml::from_str("[profiles.mine.fields.mood]\nvorbis = \"MOOD\"\n[library]\nbogus = 1\n").unwrap();
        assert_eq!(unknown_keys(&known, &layer, ""), vec!["library.bogus".to_string()]);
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

    /// Renamed keys keep working from both files; the user's own config.toml is never rewritten (docs/UI_FEEDBACK_2026-12-13.md B1).
    #[test]
    fn old_key_names_still_load_and_are_reported() {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        let user_text = "[library]\nexclude_hidden = false\n[interface]\nclose_to_background = false\n";
        std::fs::write(paths.config_file(), user_text).unwrap();
        let fs = AppFs::new(&paths);
        fs.create_dir_all(&paths.overrides_dir()).unwrap();
        fs.write_atomic(
            &paths.override_config_file(),
            b"[interface]\nspectrum_height = 160\nbogus = 1\n",
        )
        .unwrap();
        let loaded = load(&paths).unwrap();
        assert_eq!(loaded.config.spectrum.height, 160);
        assert!(
            loaded.config.library.show_hidden,
            "exclude_hidden = false means show_hidden"
        );
        assert!(loaded.notices.contains(&ConfigNotice::Renamed {
            file: paths.override_config_file(),
            old: "interface.spectrum_height".into(),
            new: Some("spectrum.height".into()),
        }));
        assert!(loaded.notices.contains(&ConfigNotice::Renamed {
            file: paths.config_file(),
            old: "interface.close_to_background".into(),
            new: None,
        }));
        assert!(
            loaded
                .notices
                .iter()
                .any(|n| matches!(n, ConfigNotice::Unknown { key, .. } if key == "interface.bogus"))
        );
        assert_eq!(std::fs::read_to_string(paths.config_file()).unwrap(), user_text);
        // The override file IS rewritten, once.
        let applied = crate::config_migrate::migrate_override_file(&fs, &paths).unwrap();
        assert_eq!(applied.len(), 1);
        assert!(
            crate::config_migrate::migrate_override_file(&fs, &paths)
                .unwrap()
                .is_empty()
        );
        let after = load(&paths).unwrap();
        assert_eq!(after.config.spectrum.height, 160);
        assert!(
            !after
                .notices
                .iter()
                .any(|n| n.file() == paths.override_config_file() && matches!(n, ConfigNotice::Renamed { .. }))
        );
    }

    #[test]
    fn missing_files_give_defaults_and_create_nothing() {
        let t = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted_at(t.path());
        assert_eq!(load(&paths).unwrap().config, Config::default());
        assert!(!paths.config_dir.exists());
    }

    #[test]
    fn split_rules_follow_the_profile_of_each_folder() {
        let cfg: Config = toml::from_str(
            r#"
            [[libraries]]
            name = "Pop"
            roots = ["/m/pop"]
            profile = "pop"
            [[libraries]]
            name = "Jazz"
            roots = ["/m/jazz"]
            folder_profiles = { "/m/jazz/live" = "live" }
            [profiles.pop]
            split_separators = [";", " & "]
            [profiles.live]
            split_separators = []
            "#,
        )
        .unwrap();
        let r = cfg.split_rules();
        assert_eq!(r.for_path(Path::new("/m/pop/a/1.flac")), [";", " & "]);
        assert_eq!(
            r.for_path(Path::new("/m/jazz/b/1.flac")),
            [";"],
            "built-in default profile"
        );
        assert!(
            r.for_path(Path::new("/m/jazz/live/1.flac")).is_empty(),
            "the folder profile wins"
        );
        let mut other = cfg.clone();
        other.profiles.get_mut("pop").unwrap().split_separators = vec![";".into()];
        let changed = r.changed_folders(&other.split_rules());
        assert_eq!(changed, [PathBuf::from("/m/pop")], "only the pop library is read again");
    }

    #[test]
    fn the_old_global_split_list_still_applies_without_a_default_profile() {
        let mut cfg = Config::default();
        assert_eq!(cfg.profile_named("default").split_separators, [";"]);
        cfg.library.artist_split_separators = vec![" / ".into()];
        assert_eq!(cfg.profile_named("default").split_separators, [" / "]);
        cfg.profiles.insert("default".into(), Profile::default());
        assert_eq!(
            cfg.profile_named("default").split_separators,
            [";"],
            "a real profile wins"
        );
    }

    #[test]
    fn profile_users_and_renaming_follow_libraries_and_folders() {
        let cfg: Config = toml::from_str(
            r#"
            [[libraries]]
            name = "Jazz"
            roots = ["/m/jazz"]
            profile = "jazz"
            folder_profiles = { "/m/jazz/live" = "jazz" }
            [[libraries]]
            name = "Pop"
            roots = ["/m/pop"]
            [profiles.jazz]
            "#,
        )
        .unwrap();
        assert_eq!(cfg.profile_users("jazz").len(), 2);
        assert!(cfg.profile_users("nobody").is_empty());
        let libs = cfg.libraries_renaming_profile("jazz", "swing");
        assert_eq!(libs[0].profile, "swing");
        assert_eq!(libs[0].folder_profiles.values().next().unwrap(), "swing");
        assert_eq!(libs[1].profile, "default", "other libraries are not touched");
    }
}
