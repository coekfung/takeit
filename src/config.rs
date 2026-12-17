use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Error, Result, anyhow};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    #[default]
    Png,
    Jpg,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Auto,
    En,
    Zh,
}

impl Language {
    pub fn resolve(self) -> String {
        match self {
            Self::Auto => sys_locale::get_locale().unwrap_or_else(|| "en".to_string()),
            Self::En => "en".to_string(),
            Self::Zh => "zh".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeysConfig {
    pub capture: String,
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            capture: default_capture_hotkey().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub save_dir: PathBuf,
    pub format: ImageFormat,
    pub log_level: LogLevel,
    pub language: Language,
    pub hotkeys: HotkeysConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            save_dir: dirs::picture_dir().unwrap_or_else(|| PathBuf::from(".")),
            format: ImageFormat::default(),
            log_level: LogLevel::default(),
            language: Language::default(),
            hotkeys: HotkeysConfig::default(),
        }
    }
}

impl Config {
    pub fn dir() -> Result<PathBuf> {
        let dir = dirs::config_dir().context("failed to determine config directory")?;
        Ok(dir.join("takeit"))
    }

    pub fn load() -> Result<(Self, PathBuf)> {
        let dir = Self::dir()?;
        let path = dir.join("config.toml");
        if !path.exists() {
            let config = Self::default();
            fs::create_dir_all(&dir)
                .with_context(|| format!("failed to create config directory {}", dir.display()))?;
            let raw =
                toml::to_string_pretty(&config).context("failed to serialize default config")?;
            fs::write(&path, raw)
                .with_context(|| format!("failed to write default config {}", path.display()))?;
            return Ok((config, dir));
        }

        let content = fs::read_to_string(&path)
            .with_context(|| format!("failed to read config {}", path.display()))?;
        let config =
            toml::from_str(&content).map_err(|err| format_parse_error(&path, &content, &err))?;
        Ok((config, dir))
    }
}

fn format_parse_error(path: &Path, content: &str, err: &toml::de::Error) -> Error {
    let message = err.message().replace('\n', "; ");
    match err.span() {
        Some(span) => {
            let offset = span.start.min(content.len().saturating_sub(1));
            let line = content.as_bytes()[..offset]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1;
            anyhow!("invalid config {}:{line}: {message}", path.display())
        }
        None => anyhow!("invalid config {}: {message}", path.display()),
    }
}

fn default_capture_hotkey() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Cmd+Shift+A"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "Ctrl+Shift+A"
    }
}
