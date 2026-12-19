use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffLayout {
    #[default]
    Split,
    Unified,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub light: Option<String>,
    pub dark: Option<String>,
    pub zed: bool,
    pub appearance: Appearance,
    pub font_family: Option<String>,
    pub mono_font_family: Option<String>,
    pub font_size: Option<f32>,
    pub mono_font_size: Option<f32>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            light: None,
            dark: None,
            zed: true,
            appearance: Appearance::System,
            font_family: None,
            mono_font_family: None,
            font_size: None,
            mono_font_size: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LspConfig {
    pub auto_start: bool,
    /// Whether to use the servers Zed has installed and set up.
    pub zed: bool,
    pub rust_analyzer: Option<PathBuf>,
    /// The servers to try for a language, by the language's name.
    pub languages: BTreeMap<String, Vec<String>>,
    pub servers: BTreeMap<String, crate::languages::ServerConfig>,
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            auto_start: true,
            zed: true,
            rust_analyzer: None,
            languages: BTreeMap::new(),
            servers: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub diff: DiffLayout,
    pub wrap: bool,
    pub theme: ThemeConfig,
    pub lsp: LspConfig,
    pub keys: BTreeMap<String, String>,
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OGRE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("ogre")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn themes_dir() -> PathBuf {
    config_dir().join("themes")
}

pub fn load() -> Result<Config> {
    let path = config_path();
    if !path.exists() {
        return Ok(Config::default());
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

pub fn write_default() -> Result<PathBuf> {
    let path = config_path();
    if path.exists() {
        anyhow::bail!("{} already exists", path.display());
    }
    std::fs::create_dir_all(config_dir())?;
    std::fs::write(&path, DEFAULT_CONFIG)?;
    Ok(path)
}

pub const DEFAULT_CONFIG: &str = r#"diff = "split"
wrap = false

[theme]
# light = "Ogre Light"
# dark = "Ogre Dark"
zed = true
appearance = "system"
# font_family = "IBM Plex Sans"
# mono_font_family = "Lilex"
# font_size = 14
# mono_font_size = 12.5

[lsp]
auto_start = true
# Use the language servers Zed has installed, and its `lsp` settings.
zed = true
# rust_analyzer = "/path/to/rust-analyzer"

# [lsp.languages]
# Python = ["ty"]

# [lsp.servers.ty]
# command = ["/path/to/ty", "server"]
# initialization_options = { }

[keys]
# "cmd-k" = "command_palette"
# "]" = "next_file"
# "n" = ""
"#;

pub fn user_theme_files() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(themes_dir()) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_config_file_matches_the_defaults() -> Result<()> {
        let parsed: Config = toml::from_str(DEFAULT_CONFIG)?;
        let default = Config::default();
        assert_eq!(parsed.diff, default.diff);
        assert_eq!(parsed.wrap, default.wrap);
        assert_eq!(parsed.theme.zed, default.theme.zed);
        assert_eq!(parsed.theme.appearance, default.theme.appearance);
        assert_eq!(parsed.theme.light, None);
        assert_eq!(parsed.lsp.auto_start, default.lsp.auto_start);
        assert!(parsed.keys.is_empty());
        Ok(())
    }

    #[test]
    fn an_empty_config_is_the_default() -> Result<()> {
        let parsed: Config = toml::from_str("")?;
        assert_eq!(parsed.diff, DiffLayout::Split);
        assert!(!parsed.wrap);
        assert!(parsed.theme.zed);
        assert!(parsed.lsp.auto_start);
        Ok(())
    }

    #[test]
    fn settings_and_keys_are_read() -> Result<()> {
        let parsed: Config = toml::from_str(
            r#"
            diff = "unified"
            wrap = true
            [theme]
            dark = "Gruvbox"
            appearance = "dark"
            font_size = 15
            [lsp]
            auto_start = false
            rust_analyzer = "/opt/ra"
            [keys]
            "cmd-k" = "command_palette"
            "n" = ""
            "#,
        )?;
        assert_eq!(parsed.diff, DiffLayout::Unified);
        assert!(parsed.wrap);
        assert_eq!(parsed.theme.dark.as_deref(), Some("Gruvbox"));
        assert_eq!(parsed.theme.appearance, Appearance::Dark);
        assert_eq!(parsed.theme.font_size, Some(15.0));
        assert!(parsed.theme.zed);
        assert!(!parsed.lsp.auto_start);
        assert_eq!(parsed.lsp.rust_analyzer, Some(PathBuf::from("/opt/ra")));
        assert_eq!(parsed.keys["cmd-k"], "command_palette");
        assert_eq!(parsed.keys["n"], "");
        Ok(())
    }

    #[test]
    fn unknown_values_are_rejected() {
        assert!(toml::from_str::<Config>(r#"diff = "sideways""#).is_err());
        assert!(toml::from_str::<Config>("[theme]\nappearance = \"dim\"").is_err());
    }
}
