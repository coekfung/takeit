use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Error, Result, anyhow};
use documented::DocumentedFields;
use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Table};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, DocumentedFields)]
#[serde(default)]
pub struct HotkeysConfig {
    /// Trigger screenshot capture
    pub capture: String,
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            capture: default_capture_hotkey().to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, DocumentedFields)]
#[serde(default)]
pub struct Config {
    /// Directory where saved screenshots are stored
    pub save_dir: PathBuf,
    /// Image format: "png" | "jpg"
    pub format: ImageFormat,
    /// Log level: "error" | "warn" | "info" | "debug" | "trace"
    pub log_level: LogLevel,
    /// UI language: "auto" | "en" | "zh"
    pub language: Language,
    /// Global keyboard shortcuts (set "" to disable)
    pub hotkeys: HotkeysConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            save_dir: dirs::picture_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("takeit"),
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
            let raw = config.render_default()?;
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

    fn render_default(&self) -> Result<String> {
        let raw = toml::to_string_pretty(self).context("failed to serialize default config")?;
        let mut doc: DocumentMut = raw
            .parse()
            .context("failed to parse generated default config")?;
        attach_docs::<Self>(doc.as_table_mut());
        if let Some(hotkeys) = doc.get_mut("hotkeys").and_then(Item::as_table_mut) {
            attach_docs::<HotkeysConfig>(hotkeys);
        }
        Ok(doc.to_string())
    }
}

fn attach_docs<T: DocumentedFields>(table: &mut Table) {
    let mut first = true;
    for (mut key, item) in table.iter_mut() {
        let Ok(doc) = T::get_field_docs(key.get()) else {
            continue;
        };
        let prefix = format_doc_prefix(doc, !first);
        first = false;
        match item {
            Item::Table(sub) => sub.decor_mut().set_prefix(prefix),
            _ => key.leaf_decor_mut().set_prefix(prefix),
        }
    }
}

fn format_doc_prefix(doc: &str, leading_newline: bool) -> String {
    let mut out = String::new();
    if leading_newline {
        out.push('\n');
    }
    for line in doc.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push_str("#\n");
        } else {
            out.push_str("# ");
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_round_trips() {
        let config = Config::default();
        let rendered = config.render_default().unwrap();
        let parsed: Config = toml::from_str(&rendered).unwrap();
        assert_eq!(parsed, config);
    }
}
