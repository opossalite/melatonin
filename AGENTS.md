# Rules for AI agents working on Melatonin

Read in this order: this file → `docs/ARCHITECTURE.md` → `docs/IMPLEMENTATION_PLAN.md` (pick the first unchecked task) → `Specification.md` for anything unclear. For tag editing, artwork, verification and ReplayGain work: `docs/TAGGING_PLAN.md` (its §0 decisions override `docs/TAGGING_SPEC.md`).

## Build environment
The host is Fedora Silverblue. The toolchain and libraries live in the **`diamond` distrobox (Arch)**. `cargo` on the host is a wrapper that runs inside it automatically. GTK 4.24, libadwaita 1.10 and GStreamer 1.28 are installed there. Building also needs `clang` (bindgen for the `pipewire` crate); CI installs it in `.github/workflows/ci.yml`.
- Build: `cargo build` · Test: `cargo test --workspace` · Lint: `cargo clippy --workspace --all-targets`
- Run other binaries inside the box: `distrobox-enter -n diamond -- <cmd>`. Do **not** export `XDG_*` on the host (it breaks distrobox). Use a wrapper script that exports them inside.
- Try the UI with a fixture library: `cargo run -p melatonin-testkit --example make_library -- <scratch>/music`, then put `[library]\nroots = ["<scratch>/music"]` in `<XDG_DATA_HOME>/melatonin/overrides/config.toml` (the override file lives in the DATA dir, not the config dir).
- D-Bus tests (MPRIS, sound-card reservation) skip themselves unless run on a private bus: `distrobox-enter -n diamond -- env MELATONIN_TEST_DBUS=1 dbus-run-session -- cargo test -p melatonin-audio -p melatonin-mpris`. Never run them on the desktop's bus.
- Run isolated (never touch the user's real data): a script exporting `XDG_CONFIG_HOME/XDG_DATA_HOME/XDG_CACHE_HOME` to a scratch dir and `MELATONIN_AUDIO_SINK=fakesink`, then `exec target/debug/melatonin`.

## Hard rules
1. **Never modify user music or image files** (spec §18), with one exception: `melatonin-tagedit`'s save pipeline, after an explicit Save the user confirmed in the preview (`docs/TAGGING_PLAN.md`). It replaces a file only through `AppFs::replace_verified`, which refuses unless the audio was verified identical. All filesystem mutation goes through `melatonin_core::fs_safety::AppFs`. Never add `#[allow(clippy::disallowed_methods)]` outside `fs_safety.rs`, `melatonin-tagedit/src/formats/` and test code.
2. **Never write to `~/.config/melatonin`.** Settings go to `overrides/config.toml` via `config::write_override`.
3. **lofty write/save APIs only in `melatonin-tagedit/src/formats/`**, and only on the temp copy that `AppFs::replace_verified` hands to the write closure. `clippy.toml` bans them everywhere else.
4. No `unsafe` (workspace lint `unsafe_code = "deny"`).
5. The UI thread does no blocking I/O, no network, and no DB writes. Use service commands and events.
6. No hardcoded colors in the UI. Use the `mel-*` CSS classes or `Theme` fields.
7. DB migrations are append-only.
8. New config keys: struct field + `Default` + `default_config.toml` with a comment (tests enforce this).
9. Keep each crate's responsibility. `core` stays free of GTK, GStreamer, SQLite and network code.
10. Every bug fix gets a regression test when it is pure logic.

## Conventions
- Errors: `thiserror` enums in library crates, `anyhow` only in the binary. User-facing failures become `Event::Toast` with a plain-language message.
- Logging: `tracing` (`MELATONIN_LOG=debug`). Never log full lyrics, tokens or credentials.
- Tests that create files use `tempfile`. Network is never used in tests (use saved fixtures).
- Format with `cargo fmt` (`rustfmt.toml`: max_width 120).
- Keep the `STATUS:` notes in module headers current when you finish something.
- When done with a task: tick it in `docs/IMPLEMENTATION_PLAN.md` and add any new edge case to ARCHITECTURE §11.
