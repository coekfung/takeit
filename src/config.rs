use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    #[default]
    Png,
    Jpg,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hotkey: String,
    pub save_dir: PathBuf,
    pub format: ImageFormat,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: default_hotkey().to_string(),
            save_dir: dirs::picture_dir().unwrap_or_else(|| PathBuf::from(".")),
            format: ImageFormat::default(),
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
        let config = toml::from_str(&content)
            .with_context(|| format!("failed to parse config {}", path.display()))?;
        Ok((config, dir))
    }
}

fn default_hotkey() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Cmd+Shift+A"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "Ctrl+Shift+A"
    }
}
