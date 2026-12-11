//! Melatonin: a local music player.
//!
//! The binary is thin: CLI, logging, then the GTK application (`ui`). All logic lives in
//! the library crates behind `melatonin-service`.

mod ui;

use clap::Parser;
use melatonin_core::config;
use melatonin_core::paths::AppPaths;

#[derive(Parser, Debug)]
#[command(name = "melatonin", version, about = "A local music player")]
struct Cli {
    /// Print every file and directory location Melatonin uses, then exit.
    #[arg(long)]
    paths: bool,
    /// Print the fully documented default config.toml, then exit.
    #[arg(long)]
    print_default_config: bool,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let paths = AppPaths::from_env();

    if cli.print_default_config {
        print!("{}", config::DEFAULT_CONFIG_TOML);
        return Ok(());
    }

    let loaded = config::load(&paths);
    if cli.paths {
        let cfg = loaded.as_ref().map(|l| l.config.clone()).unwrap_or_default();
        print!("{}", paths.describe(&cfg.managed_playlists_dir(&paths)));
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("MELATONIN_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,melatonin=debug")),
        )
        .init();

    // A broken config must not prevent startup: use defaults and tell the user.
    let (cfg, startup_warnings) = match loaded {
        Ok(l) => (l.config, l.warnings),
        Err(e) => (
            config::Config::default(),
            vec![format!("Configuration not loaded, using defaults: {e}")],
        ),
    };
    for w in &startup_warnings {
        tracing::warn!("{w}");
    }

    ui::run(paths, cfg, startup_warnings);
    Ok(())
}
