use std::path::Path;
use std::{fs, io};

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, fmt};

use crate::config::LogLevel;

pub fn init(level: LogLevel, dir: &Path) -> Result<WorkerGuard> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create log directory {}", dir.display()))?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("takeit")
        .filename_suffix("log")
        .max_log_files(7)
        .build(dir)
        .with_context(|| format!("failed to initialize log appender in {}", dir.display()))?;

    let (file_writer, guard) = tracing_appender::non_blocking(appender);
    let lvl = level.as_str();
    let default_other = match level {
        LogLevel::Error => "error",
        _ => "warn",
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(format!(
            "takeit={lvl},takeit_app={lvl},takeit_capture={lvl},takeit_overlay={lvl},takeit_pin={lvl},takeit_egui={lvl},takeit_gfx={lvl},{default_other}"
        ))
    });

    let file_layer = fmt::layer().with_ansi(false).with_writer(file_writer);
    let stderr_layer = cfg!(debug_assertions).then(|| fmt::layer().with_writer(io::stderr));

    tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .try_init()
        .context("failed to initialize tracing subscriber")?;

    Ok(guard)
}
