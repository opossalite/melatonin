//! Melatonin: a local music player.
//!
//! The binary is thin: CLI, logging, then the GTK application (`ui`). All logic lives in
//! the library crates behind `melatonin-service`.

mod ui;

use clap::Parser;
use melatonin_core::config::{self};
use melatonin_core::config_migrate;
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

    let _log_guard = init_logging(&paths);

    // Old key names in Melatonin's own override file are rewritten once (the loader already honored them in memory).
    if let Err(e) = config_migrate::migrate_override_file(&melatonin_core::fs_safety::AppFs::new(&paths), &paths) {
        tracing::warn!("could not update old settings keys: {e}");
    }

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

/// Log to stderr and, when possible, to `~/.cache/melatonin/logs/melatonin.log.<date>`
/// (daily files, the 3 most recent kept). A logging problem never prevents startup.
/// The returned guard flushes the file on drop: keep it alive until exit.
fn init_logging(paths: &AppPaths) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let filter = tracing_subscriber::EnvFilter::try_from_env("MELATONIN_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,melatonin=debug"));
    let stderr = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);

    // The directory is created through AppFs (the only code allowed to create directories).
    let log_dir = paths.log_dir();
    let file_writer = melatonin_core::fs_safety::AppFs::new(paths)
        .create_dir_all(&log_dir)
        .ok()
        .and_then(|()| {
            tracing_appender::rolling::RollingFileAppender::builder()
                .rotation(tracing_appender::rolling::Rotation::DAILY)
                .filename_prefix("melatonin.log")
                .max_log_files(3)
                .build(&log_dir)
                .ok()
        });
    match file_writer {
        Some(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let file = tracing_subscriber::fmt::layer().with_ansi(false).with_writer(writer);
            tracing_subscriber::registry()
                .with(filter)
                .with(stderr)
                .with(file)
                .init();
            Some(guard)
        }
        None => {
            tracing_subscriber::registry().with(filter).with(stderr).init();
            eprintln!("warning: could not open the log file in {}", log_dir.display());
            None
        }
    }
}
