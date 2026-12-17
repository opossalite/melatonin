//! Themes (spec §16): TOML files → a validated [`Theme`] → GTK CSS.
//!
//! Resolution of a theme name, first match wins:
//!   1. `~/.config/melatonin/themes/<name>.toml` (hand-written, read-only for us)
//!   2. `~/.local/share/melatonin/themes/<name>.toml` (duplicated through the GUI)
//!   3. built-in themes (embedded, never editable)
//!
//! A theme file may be partial. It is deep-merged onto `meta.inherits` (default:
//! `spotify-dark`), so users only write what they change. `inherits` chains are
//! followed up to 8 levels, and cycles are rejected.
//!
//! The UI never hardcodes colors. Widgets use the CSS classes listed in
//! [`CSS_CLASSES`]. Custom-drawn widgets (spectrum, waveform) read [`Theme`] directly.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::config::{SpectrumColorScheme, deep_merge};

pub const DEFAULT_THEME: &str = "spotify-dark";

pub const BUILTIN_THEMES: &[(&str, &str)] = &[
    ("spotify-dark", include_str!("../themes/spotify-dark.toml")),
    ("gruvbox-dark", include_str!("../themes/gruvbox-dark.toml")),
    ("purple-dark", include_str!("../themes/purple-dark.toml")),
    ("paper-light", include_str!("../themes/paper-light.toml")),
    ("solar-light", include_str!("../themes/solar-light.toml")),
    ("nord-dark", include_str!("../themes/nord-dark.toml")),
    ("catppuccin-mocha", include_str!("../themes/catppuccin-mocha.toml")),
    ("dracula", include_str!("../themes/dracula.toml")),
    ("tokyo-night", include_str!("../themes/tokyo-night.toml")),
    ("one-dark", include_str!("../themes/one-dark.toml")),
    ("high-contrast-dark", include_str!("../themes/high-contrast-dark.toml")),
    (
        "high-contrast-light",
        include_str!("../themes/high-contrast-light.toml"),
    ),
    ("adwaita-light", include_str!("../themes/adwaita-light.toml")),
];

/// CSS classes the generated stylesheet styles. The UI must use these, not inline colors.
pub const CSS_CLASSES: &[&str] = &[
    "mel-topbar",
    "mel-sidebar",
    "mel-rail",
    "mel-content",
    "mel-nowplaying",
    "mel-playbar",
    "mel-spectrum",
    "mel-card",
    "mel-row",
    "mel-row-playing",
    "mel-row-unavailable",
    "mel-row-header",
    "mel-title-xl",
    "mel-title",
    "mel-subtitle",
    "mel-dim",
    "mel-play-button",
    "mel-link",
    "mel-image-button",
    "mel-icon-button",
    "mel-row-hover",
    "mel-artwork",
    "mel-viewer-backdrop",
    "mel-viewer-open",
    "mel-lyrics-line",
    "mel-lyrics-active",
    "mel-badge",
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub fn parse(s: &str) -> Result<Self, String> {
        let h = s
            .trim()
            .strip_prefix('#')
            .ok_or_else(|| format!("color `{s}` must start with #"))?;
        let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).map_err(|_| format!("bad color `{s}`"));
        let nib = |i: usize| {
            u8::from_str_radix(&h[i..i + 1], 16)
                .map(|v| v * 17)
                .map_err(|_| format!("bad color `{s}`"))
        };
        if !h.is_ascii() {
            return Err(format!("bad color `{s}`"));
        }
        match h.len() {
            3 => Ok(Color {
                r: nib(0)?,
                g: nib(1)?,
                b: nib(2)?,
                a: 255,
            }),
            6 => Ok(Color {
                r: byte(0)?,
                g: byte(2)?,
                b: byte(4)?,
                a: 255,
            }),
            8 => Ok(Color {
                r: byte(0)?,
                g: byte(2)?,
                b: byte(4)?,
                a: byte(6)?,
            }),
            _ => Err(format!("color `{s}` must be #rgb, #rrggbb or #rrggbbaa")),
        }
    }
    pub fn to_css(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("rgba({},{},{},{:.3})", self.r, self.g, self.b, self.a as f64 / 255.0)
        }
    }
    /// For cairo / custom drawing.
    pub fn to_f64(self) -> (f64, f64, f64, f64) {
        (
            self.r as f64 / 255.0,
            self.g as f64 / 255.0,
            self.b as f64 / 255.0,
            self.a as f64 / 255.0,
        )
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let hex = if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        };
        s.serialize_str(&hex)
    }
}
impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Color::parse(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Variant {
    Dark,
    Light,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Theme {
    pub meta: ThemeMeta,
    pub colors: ThemeColors,
    pub spectrum: SpectrumColors,
    pub typography: Typography,
    pub shape: Shape,
    pub spacing: Spacing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeMeta {
    pub name: String,
    pub variant: Variant,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherits: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeColors {
    pub window_bg: Color,
    pub sidebar_bg: Color,
    pub content_bg: Color,
    pub nowplaying_bg: Color,
    pub playbar_bg: Color,
    pub topbar_bg: Color,
    pub card_bg: Color,
    pub card_hover_bg: Color,
    pub popover_bg: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub text_disabled: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub on_accent: Color,
    pub border: Color,
    pub hover: Color,
    pub selection: Color,
    pub playing: Color,
    pub error: Color,
    pub warning: Color,
    pub success: Color,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpectrumColors {
    pub background: Color,
    /// Bottom → top gradient stops for bars.
    pub gradient: Vec<Color>,
    pub peak: Color,
    pub grid: Color,
    pub labels: Color,
    pub waveform_played: Color,
    pub waveform_unplayed: Color,
    pub waveform_cursor: Color,
}

/// The spectrum-only colors of the classic palette (`themes/spectrum-classic.toml`).
#[derive(Deserialize)]
struct SpectrumPalette {
    background: Color,
    gradient: Vec<Color>,
    peak: Color,
    grid: Color,
    labels: Color,
}

/// The spectrum colors to draw with: the theme's, or the classic palette laid over them (the seek
/// bar's waveform colors always come from the theme).
pub fn spectrum_colors(
    theme: &SpectrumColors,
    scheme: SpectrumColorScheme,
    custom: &crate::config::SpectrumCustomColors,
) -> SpectrumColors {
    match scheme {
        SpectrumColorScheme::Custom => SpectrumColors {
            background: custom.background,
            gradient: if custom.gradient.len() >= 2 {
                custom.gradient.clone()
            } else {
                theme.gradient.clone()
            },
            peak: custom.peak,
            grid: custom.grid,
            labels: custom.labels,
            ..theme.clone()
        },
        SpectrumColorScheme::Theme => theme.clone(),
        SpectrumColorScheme::Classic => {
            let p: SpectrumPalette = toml::from_str(include_str!("../themes/spectrum-classic.toml"))
                .expect("the embedded classic palette is valid");
            SpectrumColors {
                background: p.background,
                gradient: p.gradient,
                peak: p.peak,
                grid: p.grid,
                labels: p.labels,
                ..theme.clone()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Typography {
    pub font_family: String,
    pub base_size_pt: f32,
    pub small_scale: f32,
    pub title_scale: f32,
    pub title_xl_scale: f32,
    pub lyrics_scale: f32,
    pub bold_weight: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shape {
    pub radius_small: f32,
    pub radius_medium: f32,
    pub radius_large: f32,
    pub artwork_radius: f32,
    /// Use a large value (e.g. 999) for pill-shaped buttons.
    pub button_radius: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spacing {
    /// Base unit in px. Paddings are multiples of it.
    pub unit: f32,
}

#[derive(Debug, thiserror::Error)]
pub enum ThemeError {
    #[error("theme `{0}` not found")]
    NotFound(String),
    #[error("theme `{name}` ({path}): {message}")]
    Invalid {
        name: String,
        path: String,
        message: String,
    },
    #[error("theme inheritance cycle or depth > 8 at `{0}`")]
    Cycle(String),
}

/// Where themes are looked up.
#[derive(Debug, Clone)]
pub struct ThemeDirs {
    pub user: PathBuf,
    pub duplicated: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeOrigin {
    BuiltIn,
    Duplicated(PathBuf),
    User(PathBuf),
}

#[derive(Debug, Clone)]
pub struct ThemeListing {
    pub name: String,
    pub display_name: String,
    pub origin: ThemeOrigin,
}

fn source_for(dirs: &ThemeDirs, name: &str) -> Option<(String, ThemeOrigin)> {
    if name.contains('/') || name.starts_with('.') {
        return None;
    }
    for (dir, user) in [(&dirs.user, true), (&dirs.duplicated, false)] {
        let p = dir.join(format!("{name}.toml"));
        if let Ok(text) = std::fs::read_to_string(&p) {
            let origin = if user {
                ThemeOrigin::User(p)
            } else {
                ThemeOrigin::Duplicated(p)
            };
            return Some((text, origin));
        }
    }
    BUILTIN_THEMES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, t)| (t.to_string(), ThemeOrigin::BuiltIn))
}

/// Load a theme by name, applying inheritance.
pub fn load_theme(dirs: &ThemeDirs, name: &str) -> Result<Theme, ThemeError> {
    let table = resolve_table(dirs, name, 0, &mut Vec::new())?;
    toml::Value::Table(table)
        .try_into()
        .map_err(|e: toml::de::Error| ThemeError::Invalid {
            name: name.into(),
            path: name.into(),
            message: e.to_string(),
        })
}

fn resolve_table(
    dirs: &ThemeDirs,
    name: &str,
    depth: usize,
    chain: &mut Vec<String>,
) -> Result<toml::Table, ThemeError> {
    if depth > 8 || chain.iter().any(|c| c == name) {
        return Err(ThemeError::Cycle(name.into()));
    }
    chain.push(name.into());
    let (text, origin) = source_for(dirs, name).ok_or_else(|| ThemeError::NotFound(name.into()))?;
    let path = match &origin {
        ThemeOrigin::BuiltIn => format!("built-in {name}"),
        ThemeOrigin::User(p) | ThemeOrigin::Duplicated(p) => p.display().to_string(),
    };
    let mut table: toml::Table = toml::from_str(&text).map_err(|e| ThemeError::Invalid {
        name: name.into(),
        path: path.clone(),
        message: e.to_string(),
    })?;
    let parent = table
        .get("meta")
        .and_then(|m| m.get("inherits"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| (origin != ThemeOrigin::BuiltIn || name != DEFAULT_THEME).then(|| DEFAULT_THEME.to_string()))
        .filter(|p| p != name);
    // `inherits` describes this file only; do not let it leak into the merged result.
    if let Some(toml::Value::Table(meta)) = table.get_mut("meta") {
        meta.remove("inherits");
        meta.entry("name").or_insert_with(|| toml::Value::String(name.into()));
    }
    match parent {
        Some(p) => {
            let mut base = resolve_table(dirs, &p, depth + 1, chain)?;
            deep_merge(&mut base, table);
            Ok(base)
        }
        None => Ok(table),
    }
}

/// All themes available, for the settings UI. Shadowed names appear once.
pub fn list_themes(dirs: &ThemeDirs) -> Vec<ThemeListing> {
    let mut by_name: BTreeMap<String, ThemeListing> = BTreeMap::new();
    for (n, text) in BUILTIN_THEMES {
        by_name.insert(n.to_string(), listing(n, text, ThemeOrigin::BuiltIn));
    }
    for (dir, user) in [(&dirs.duplicated, false), (&dirs.user, true)] {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("toml") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            let origin = if user {
                ThemeOrigin::User(p.clone())
            } else {
                ThemeOrigin::Duplicated(p.clone())
            };
            by_name.insert(stem.to_string(), listing(stem, &text, origin));
        }
    }
    by_name.into_values().collect()
}

fn listing(name: &str, text: &str, origin: ThemeOrigin) -> ThemeListing {
    let display_name = toml::from_str::<toml::Table>(text)
        .ok()
        .and_then(|t| t.get("meta")?.get("name")?.as_str().map(str::to_string))
        .unwrap_or_else(|| name.to_string());
    ThemeListing {
        name: name.into(),
        display_name,
        origin,
    }
}

/// The fully-resolved TOML of a theme, to write as an editable duplicate.
pub fn duplicate_theme_toml(theme: &Theme, new_display_name: &str) -> String {
    let mut t = theme.clone();
    t.meta.name = new_display_name.to_string();
    t.meta.inherits = None;
    format!(
        "# Duplicated from a Melatonin theme. Edit freely: changes apply immediately.\n{}",
        toml::to_string_pretty(&t).expect("theme serializes")
    )
}

/// Generate the application stylesheet.
pub fn to_css(t: &Theme) -> String {
    let c = &t.colors;
    let ty = &t.typography;
    let sh = &t.shape;
    let u = t.spacing.unit;
    let mut css = String::new();
    // libadwaita ≥ 1.6 named colors (CSS custom properties).
    css.push_str(":root {\n");
    for (var, col) in [
        ("window-bg-color", c.window_bg),
        ("window-fg-color", c.text),
        ("view-bg-color", c.content_bg),
        ("view-fg-color", c.text),
        ("headerbar-bg-color", c.topbar_bg),
        ("headerbar-fg-color", c.text),
        ("headerbar-backdrop-color", c.topbar_bg),
        ("sidebar-bg-color", c.sidebar_bg),
        ("sidebar-fg-color", c.text),
        ("card-bg-color", c.card_bg),
        ("card-fg-color", c.text),
        ("popover-bg-color", c.popover_bg),
        ("popover-fg-color", c.text),
        ("dialog-bg-color", c.popover_bg),
        ("dialog-fg-color", c.text),
        ("accent-bg-color", c.accent),
        ("accent-fg-color", c.on_accent),
        ("accent-color", c.accent),
        ("destructive-bg-color", c.error),
        ("destructive-color", c.error),
        ("error-color", c.error),
        ("warning-color", c.warning),
        ("success-color", c.success),
        ("border-color", c.border),
    ] {
        css.push_str(&format!("  --{var}: {};\n", col.to_css()));
    }
    css.push_str("}\n");

    let r = |s: &str| s.to_string();
    let rules: Vec<String> = vec![
        format!(
            "window {{ font-family: {}; font-size: {}pt; }}",
            ty.font_family, ty.base_size_pt
        ),
        format!(
            ".mel-topbar {{ background-color: {}; padding: {}px {}px; }}",
            c.topbar_bg.to_css(),
            u,
            u * 2.0
        ),
        format!(
            ".mel-sidebar {{ background-color: {}; border-radius: {}px; padding: {}px; }}",
            c.sidebar_bg.to_css(),
            sh.radius_large,
            u
        ),
        // The icon rail: tall rows, so the three icons fill more of the column.
        format!(
            ".mel-rail {{ padding: {}px {}px; }} .mel-rail > row {{ padding: {}px 0; margin-bottom: {}px; }}",
            u,
            u * 0.75,
            u * 1.5,
            u * 0.5
        ),
        format!(
            ".mel-content {{ background-color: {}; border-radius: {}px; }}",
            c.content_bg.to_css(),
            sh.radius_large
        ),
        format!(
            ".mel-nowplaying {{ background-color: {}; border-radius: {}px; padding: {}px; }}",
            c.nowplaying_bg.to_css(),
            sh.radius_large,
            u * 2.0
        ),
        format!(
            ".mel-playbar {{ background-color: {}; padding: {}px {}px; }}",
            c.playbar_bg.to_css(),
            u,
            u * 2.0
        ),
        format!(
            ".mel-spectrum {{ background-color: {}; }}",
            t.spectrum.background.to_css()
        ),
        format!(
            ".mel-card {{ background-color: transparent; border-radius: {}px; padding: {}px; transition: background-color 150ms ease; }}",
            sh.radius_medium,
            u * 1.5
        ),
        format!(".mel-card:hover {{ background-color: {}; }}", c.card_hover_bg.to_css()),
        // A grid's own child draws a second hover/selection background around the card: the card keeps the one.
        r(
            "gridview.mel-content > child, gridview.mel-content > child:hover, gridview.mel-content > child:selected, \
             flowbox.mel-content > flowboxchild, flowbox.mel-content > flowboxchild:hover, \
             flowbox.mel-content > flowboxchild:selected { background: none; box-shadow: none; padding: 0; }",
        ),
        // No focus outlines anywhere (user, 2026-12-16): they showed up after switching windows and around clicked
        // covers and links. Keyboard focus is shown with the ordinary hover highlight instead.
        r("*:focus-visible { outline-color: transparent; }"),
        format!(
            "button:focus-visible:not(:checked):not(.suggested-action):not(.destructive-action):not(.mel-play-button), \
             row:focus-visible:not(:selected), \
             gridview.mel-content > child:focus-visible:not(:selected) .mel-card, \
             flowbox.mel-content > flowboxchild:focus-visible:not(:selected) .mel-card \
             {{ background-color: {}; }}",
            c.card_hover_bg.to_css()
        ),
        // The selected card (one click) shows it on the card itself, in the selection color.
        format!(
            "gridview.mel-content > child:selected .mel-card, flowbox.mel-content > flowboxchild:selected .mel-card, \
             gridview.mel-content > child:selected .mel-card:hover, flowbox.mel-content > flowboxchild:selected .mel-card:hover \
             {{ background-color: {}; }}",
            c.selection.to_css()
        ),
        // Chip lists: the chips are cards themselves, so the flowbox child around each must draw nothing (it showed a
        // second box on hover and focus).
        r(
            "flowbox.mel-chips > flowboxchild, flowbox.mel-chips > flowboxchild:hover, \
             flowbox.mel-chips > flowboxchild:selected, flowbox.mel-chips > flowboxchild:focus, \
             flowbox.mel-chips > flowboxchild:focus-visible { background: none; box-shadow: none; outline: none; padding: 2px; }",
        ),
        // The line that shows where a dragged track will land (between rows).
        format!(
            ".mel-drop-line {{ background-color: {}; min-height: 2px; border-radius: 1px; }}",
            c.accent.to_css()
        ),
        // The same line drawn on a list row's own edge: above or below it.
        format!(
            "row.mel-drop-above {{ box-shadow: inset 0 2px 0 0 {a}; }} row.mel-drop-below {{ box-shadow: inset 0 -2px 0 0 {a}; }}",
            a = c.accent.to_css()
        ),
        format!(
            ".mel-row {{ border-radius: {}px; padding: {}px {}px; }}",
            sh.radius_small,
            u * 0.5,
            u
        ),
        format!(".mel-row:hover {{ background-color: {}; }}", c.hover.to_css()),
        // Column titles above a list of `.mel-row`s: the same horizontal inset, so they line up (+1px: the
        // boxed list's border).
        format!(".mel-row-header {{ padding: {}px {}px; }}", u * 0.5, u + 1.0),
        format!(".mel-row:selected {{ background-color: {}; }}", c.selection.to_css()),
        format!(
            ".mel-row-playing .mel-title, .mel-row-playing {{ color: {}; }}",
            c.playing.to_css()
        ),
        format!(".mel-row-unavailable {{ color: {}; }}", c.text_disabled.to_css()),
        format!(
            ".mel-title-xl {{ font-size: {}pt; font-weight: 900; }}",
            ty.base_size_pt * ty.title_xl_scale
        ),
        format!(
            ".mel-title {{ font-size: {}pt; font-weight: {}; }}",
            ty.base_size_pt * ty.title_scale,
            ty.bold_weight
        ),
        format!(
            ".mel-subtitle {{ color: {}; font-size: {}pt; }}",
            c.text_secondary.to_css(),
            ty.base_size_pt * ty.small_scale
        ),
        format!(".mel-dim {{ color: {}; }}", c.text_secondary.to_css()),
        format!(
            ".mel-play-button {{ background-color: {}; color: {}; border-radius: {}px; min-width: {}px; min-height: {}px; }}",
            c.accent.to_css(),
            c.on_accent.to_css(),
            sh.button_radius,
            u * 6.0,
            u * 6.0
        ),
        format!(
            ".mel-play-button:hover {{ background-color: {}; }}",
            c.accent_hover.to_css()
        ),
        // The playbar's play button is smaller than the big one in album/playlist headers.
        format!(
            ".mel-playbar .mel-play-button {{ min-width: {}px; min-height: {}px; padding: 0; }}",
            u * 4.5,
            u * 4.5
        ),
        // A text button that looks like a label (no padding, so it lines up with the labels around it).
        r(
            ".mel-link { padding: 0; min-width: 0; min-height: 0; background: none; border: none; box-shadow: none; } \
             .mel-link:hover { background: none; } \
             .mel-link:hover label { text-decoration: underline; }",
        ),
        // The enlarged cover's backdrop: the window dimmed behind it.
        // It opens like Spotify's: the backdrop darkens, the cover fades in growing from slightly smaller; closing
        // plays it backwards. The backdrop animates its color, never its opacity: GTK does not deliver clicks to a
        // widget at opacity 0, and a fast double-click then reached the cover below and opened a second viewer.
        // (GTK skips transitions when the desktop turns animations off.)
        format!(
            ".mel-viewer-backdrop {{ background-color: rgba({r},{g},{b},0); transition: background-color 110ms ease-out; }} \
             .mel-viewer-backdrop > .mel-artwork {{ opacity: 0; transform: scale(0.92); \
             transition: opacity 110ms ease-out, transform 150ms cubic-bezier(0.2, 0.9, 0.3, 1.0); }} \
             .mel-viewer-backdrop.mel-viewer-open {{ background-color: rgba({r},{g},{b},0.8); }} \
             .mel-viewer-backdrop.mel-viewer-open > .mel-artwork {{ opacity: 1; transform: none; }}",
            r = c.window_bg.r,
            g = c.window_bg.g,
            b = c.window_bg.b
        ),
        // A button around an image: the highlight is exactly the image's shape.
        format!(
            "button.mel-image-button {{ padding: 0; min-width: 0; min-height: 0; border-radius: {}px; }} \
             button.mel-image-button .mel-artwork {{ border-radius: {}px; }}",
            sh.artwork_radius, sh.artwork_radius
        ),
        format!(
            "button.mel-icon-button {{ padding: {}px; min-width: 0; min-height: 0; border-radius: {}px; }}",
            u * 0.5,
            sh.button_radius
        ),
        // Revealed when the row is hovered or has keyboard focus; takes no extra room when hidden.
        r(".mel-row-hover { opacity: 0; transition: opacity 100ms ease; } \
             row:hover .mel-row-hover, .mel-row:hover .mel-row-hover, .mel-row-hover:focus { opacity: 1; }"),
        // Track tables (queue, playlist): the list's own row carries the one hover/selection highlight.
        format!(
            "listview.mel-content > row {{ border-radius: {}px; }} \
             listview.mel-content > row:hover {{ background-color: {}; }} \
             listview.mel-content > row:selected {{ background-color: {}; }}",
            sh.radius_small,
            c.hover.to_css(),
            c.selection.to_css()
        ),
        // The faint square shows where a cover is missing (a bare placeholder icon floated, and the grid looked
        // ragged next to real covers); a real cover hides it. Tinted from the text color, so it suits every theme.
        format!(
            ".mel-artwork {{ border-radius: {}px; background-color: alpha(currentColor, 0.07); }}",
            sh.artwork_radius
        ),
        format!(
            ".mel-lyrics-line {{ color: {}; font-size: {}pt; font-weight: {}; transition: color 200ms ease; \
             padding: {}px {}px; line-height: 1.25; }}",
            c.text_secondary.to_css(),
            ty.base_size_pt * ty.lyrics_scale,
            ty.bold_weight,
            u * 0.75,
            u
        ),
        // The class sits on the row, the color on the label inside it: target the label so it wins.
        format!(
            ".mel-lyrics-active, .mel-lyrics-active .mel-lyrics-line {{ color: {}; font-weight: {}; }}",
            c.accent.to_css(),
            ty.bold_weight
        ),
        format!(
            ".mel-badge {{ background-color: {}; color: {}; border-radius: {}px; padding: 0 {}px; }}",
            c.accent.to_css(),
            c.on_accent.to_css(),
            sh.button_radius,
            u * 0.75
        ),
        format!(
            "paned > separator {{ background-color: transparent; min-width: {}px; }}",
            u * 0.5
        ),
        r("scale.mel-seek trough, scale.mel-volume trough { min-height: 4px; }"),
        format!(
            "scale.mel-volume highlight {{ background-color: {}; }}",
            c.text.to_css()
        ),
        format!(
            "scale.mel-volume:hover highlight {{ background-color: {}; }}",
            c.accent.to_css()
        ),
    ];
    for rule in rules {
        css.push_str(&rule);
        css.push('\n');
    }
    css
}

/// Every theme file directory that should be watched for hot reload.
pub fn watch_dirs(dirs: &ThemeDirs) -> [&Path; 2] {
    [&dirs.user, &dirs.duplicated]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(t: &tempfile::TempDir) -> ThemeDirs {
        ThemeDirs {
            user: t.path().join("user"),
            duplicated: t.path().join("dup"),
        }
    }

    #[test]
    fn all_builtins_load_and_generate_css() {
        let t = tempfile::tempdir().unwrap();
        for (name, _) in BUILTIN_THEMES {
            let th = load_theme(&dirs(&t), name).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!th.spectrum.gradient.is_empty());
            assert!(to_css(&th).contains("--accent-bg-color"));
        }
    }

    /// Regression: the active-line color was set on the row but overridden by the label's own color.
    #[test]
    fn active_lyric_line_style_targets_the_label() {
        let t = tempfile::tempdir().unwrap();
        let css = to_css(&load_theme(&dirs(&t), "spotify-dark").unwrap());
        assert!(css.contains(".mel-lyrics-active .mel-lyrics-line"), "css: {css}");
    }

    #[test]
    fn the_classic_spectrum_palette_replaces_only_the_spectrum_colors() {
        let t = tempfile::tempdir().unwrap();
        let th = load_theme(&dirs(&t), "spotify-dark").unwrap();
        let custom = crate::config::SpectrumCustomColors::default();
        assert_eq!(
            spectrum_colors(&th.spectrum, SpectrumColorScheme::Theme, &custom),
            th.spectrum
        );
        let c = spectrum_colors(&th.spectrum, SpectrumColorScheme::Classic, &custom);
        assert_eq!(c.gradient.len(), 6);
        assert_eq!(c.gradient[0], Color::parse("#002064").unwrap(), "bottom is dark blue");
        assert_eq!(c.gradient[5], Color::parse("#FF0000").unwrap(), "top is red");
        assert_eq!(c.background, Color::parse("#000000").unwrap());
        assert_eq!(
            c.waveform_played, th.spectrum.waveform_played,
            "the seek bar keeps the theme"
        );
    }

    #[test]
    fn custom_spectrum_colors_come_from_the_config_and_start_as_the_classic_palette() {
        let t = tempfile::tempdir().unwrap();
        let th = load_theme(&dirs(&t), "spotify-dark").unwrap();
        let mut custom = crate::config::SpectrumCustomColors::default();
        let classic = spectrum_colors(&th.spectrum, SpectrumColorScheme::Classic, &custom);
        let c = spectrum_colors(&th.spectrum, SpectrumColorScheme::Custom, &custom);
        assert_eq!(
            (c.background, c.gradient.clone(), c.peak, c.grid, c.labels),
            (
                classic.background,
                classic.gradient,
                classic.peak,
                classic.grid,
                classic.labels
            )
        );
        custom.peak = Color::parse("#123456").unwrap();
        custom.gradient = vec![Color::parse("#000").unwrap()]; // too short to be a gradient: the theme's is used
        let c = spectrum_colors(&th.spectrum, SpectrumColorScheme::Custom, &custom);
        assert_eq!(c.peak, Color::parse("#123456").unwrap());
        assert_eq!(c.gradient, th.spectrum.gradient);
    }

    #[test]
    fn partial_user_theme_inherits() {
        let t = tempfile::tempdir().unwrap();
        let d = dirs(&t);
        std::fs::create_dir_all(&d.user).unwrap();
        std::fs::write(
            d.user.join("mine.toml"),
            "[meta]\ninherits = \"gruvbox-dark\"\n[colors]\naccent = \"#ff0000\"\n",
        )
        .unwrap();
        let th = load_theme(&d, "mine").unwrap();
        assert_eq!(th.colors.accent, Color::parse("#ff0000").unwrap());
        let gruv = load_theme(&d, "gruvbox-dark").unwrap();
        assert_eq!(th.colors.window_bg, gruv.colors.window_bg);
        assert_eq!(th.meta.name, "mine");
    }

    #[test]
    fn user_theme_shadows_builtin_and_cycles_fail() {
        let t = tempfile::tempdir().unwrap();
        let d = dirs(&t);
        std::fs::create_dir_all(&d.user).unwrap();
        std::fs::write(d.user.join("a.toml"), "[meta]\ninherits = \"b\"\n").unwrap();
        std::fs::write(d.user.join("b.toml"), "[meta]\ninherits = \"a\"\n").unwrap();
        assert!(matches!(load_theme(&d, "a"), Err(ThemeError::Cycle(_))));
        assert!(load_theme(&d, "../etc/passwd").is_err());
    }

    #[test]
    fn invalid_color_is_reported() {
        let t = tempfile::tempdir().unwrap();
        let d = dirs(&t);
        std::fs::create_dir_all(&d.user).unwrap();
        std::fs::write(d.user.join("bad.toml"), "[colors]\naccent = \"red\"\n").unwrap();
        assert!(matches!(load_theme(&d, "bad"), Err(ThemeError::Invalid { .. })));
    }

    #[test]
    fn duplicate_round_trips() {
        let t = tempfile::tempdir().unwrap();
        let d = dirs(&t);
        let th = load_theme(&d, "purple-dark").unwrap();
        let text = duplicate_theme_toml(&th, "My Purple");
        std::fs::create_dir_all(&d.duplicated).unwrap();
        std::fs::write(d.duplicated.join("my-purple.toml"), text).unwrap();
        let again = load_theme(&d, "my-purple").unwrap();
        assert_eq!(again.colors, th.colors);
        assert_eq!(again.meta.name, "My Purple");
    }
}
