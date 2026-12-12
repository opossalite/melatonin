# Melatonin

A Linux desktop music player for your local collection: a Spotify-like library, Tauon-style playback features and a musical spectrum. Your music files are never modified.

**Status: early development.** Core logic, storage, scanning, playlists, gapless playback and the spectrum engine work. Most of the UI is still to come. See `docs/IMPLEMENTATION_PLAN.md`.

## Requirements
- Rust (stable, 2024 edition)
- GTK ≥ 4.16, libadwaita ≥ 1.6
- GStreamer ≥ 1.20 with gst-plugins-base, gst-plugins-good (rgvolume, flac, wavpack), gst-libav (AAC/ALAC), and the PipeWire plugin

Arch: `pacman -S gtk4 libadwaita gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-libav gst-plugin-pipewire`
Fedora: `dnf install gtk4-devel libadwaita-devel gstreamer1-devel gstreamer1-plugins-base-devel gstreamer1-plugins-good gstreamer1-plugin-libav pipewire-gstreamer`

## Build and run
```sh
cargo build --release
./target/release/melatonin
./target/release/melatonin --paths                 # every location in use
./target/release/melatonin --print-default-config  # documented config
```

## Install
```sh
cargo build --release
install -Dm755 target/release/melatonin ~/.local/bin/melatonin
install -Dm644 data/io.github.opossalite.Melatonin.desktop ~/.local/share/applications/io.github.opossalite.Melatonin.desktop
install -Dm644 data/icons/io.github.opossalite.Melatonin.svg ~/.local/share/icons/hicolor/scalable/apps/io.github.opossalite.Melatonin.svg
install -Dm644 data/io.github.opossalite.Melatonin.metainfo.xml ~/.local/share/metainfo/io.github.opossalite.Melatonin.metainfo.xml
```
Keyboard: Space play/pause, Ctrl+←/→ previous/next, Alt+←/→ back/forward, Ctrl+F search, Ctrl+O add a music folder, Ctrl+, settings, Ctrl+Q quit.

## Configuration
Melatonin only reads `~/.config/melatonin/config.toml` (and `themes/`). It never writes there. GUI changes go to `~/.local/share/melatonin/overrides/config.toml`, which uses the same keys and takes precedence. Start from `melatonin --print-default-config`. Minimal example:

```toml
[library]
roots = ["~/Music"]

[interface]
theme = "gruvbox-dark"
```

Themes are TOML files. Copy one, change a few colours, and set `meta.inherits` to start from any built-in theme. Changes apply immediately.

## Development
See `AGENTS.md` (rules), `docs/ARCHITECTURE.md` (design), `docs/AUDIO.md` (audio decisions and bit-perfect limits) and `docs/IMPLEMENTATION_PLAN.md` (roadmap).

Debug helpers: `MELATONIN_LOG=debug`, `MELATONIN_AUDIO_SINK=fakesink`.

## License
GPL-3.0-or-later. The spectrum analysis is ported from DeaDBeeF Musical Spectrum by Christian Boxdörfer (GPL-2.0-or-later).
