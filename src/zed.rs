use std::path::PathBuf;

use anyhow::{Context as _, Result};
use serde_json::{Map, Value, json};

use crate::config::Appearance;

#[derive(Clone, Debug, Default)]
pub struct ZedSettings {
    pub light: Option<String>,
    pub dark: Option<String>,
    pub appearance: Option<Appearance>,
    pub ui_font_family: Option<String>,
    pub ui_font_size: Option<f32>,
    pub buffer_font_family: Option<String>,
    pub buffer_font_size: Option<f32>,
    pub overrides: Map<String, Value>,
}

pub fn settings_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("zed")
        .join("settings.json")
}

/// How Zed's settings choose and configure language servers; nothing when
/// there are no settings to read.
pub fn lsp_settings() -> crate::languages::ZedLsp {
    std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|text| json5::from_str::<Value>(&text).ok())
        .map(|settings| crate::languages::ZedLsp::parse(&settings))
        .unwrap_or_default()
}

pub fn settings() -> Option<ZedSettings> {
    let text = std::fs::read_to_string(settings_path()).ok()?;
    let value: Value = match json5::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            log::warn!("couldn't parse zed settings: {error}");
            return None;
        }
    };
    let mut settings = ZedSettings::default();
    match &value["theme"] {
        Value::String(name) => {
            settings.light = Some(name.clone());
            settings.dark = Some(name.clone());
        }
        Value::Object(theme) => {
            settings.light = theme
                .get("light")
                .and_then(Value::as_str)
                .map(str::to_string);
            settings.dark = theme
                .get("dark")
                .and_then(Value::as_str)
                .map(str::to_string);
            settings.appearance = match theme.get("mode").and_then(Value::as_str) {
                Some("light") => Some(Appearance::Light),
                Some("dark") => Some(Appearance::Dark),
                Some("system") => Some(Appearance::System),
                _ => None,
            };
        }
        _ => {}
    }
    settings.ui_font_family = value["ui_font_family"].as_str().map(str::to_string);
    settings.ui_font_size = value["ui_font_size"].as_f64().map(|v| v as f32);
    settings.buffer_font_family = value["buffer_font_family"].as_str().map(str::to_string);
    settings.buffer_font_size = value["buffer_font_size"].as_f64().map(|v| v as f32);
    if let Some(overrides) = value["experimental.theme_overrides"].as_object() {
        settings.overrides = overrides.clone();
    }
    Some(settings)
}

pub fn installed_theme_files() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(data) = dirs::data_dir() {
        roots.push(data.join("Zed").join("extensions").join("installed"));
        roots.push(data.join("zed").join("extensions").join("installed"));
    }
    if let Some(home) = dirs::home_dir() {
        roots.push(
            home.join(".local")
                .join("share")
                .join("zed")
                .join("extensions")
                .join("installed"),
        );
        roots.push(home.join(".config").join("zed").join("themes"));
    }
    let mut files = Vec::new();
    for root in roots {
        let Ok(extensions) = std::fs::read_dir(&root) else {
            continue;
        };
        for extension in extensions.flatten() {
            let themes = if extension.path().join("themes").is_dir() {
                extension.path().join("themes")
            } else {
                root.clone()
            };
            let Ok(entries) = std::fs::read_dir(&themes) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json") {
                    files.push(path);
                }
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

pub const BUNDLED: &[&str] = &[
    include_str!("../assets/themes/zed/one.json"),
    include_str!("../assets/themes/zed/ayu.json"),
    include_str!("../assets/themes/zed/gruvbox.json"),
];

pub fn convert_theme_set(text: &str, overrides: &Map<String, Value>) -> Result<String> {
    let set: Value = json5::from_str(text).context("parsing zed theme")?;
    let mut themes = Vec::new();
    for theme in set["themes"].as_array().into_iter().flatten() {
        let Some(name) = theme["name"].as_str() else {
            continue;
        };
        let dark = theme["appearance"].as_str() != Some("light");
        let mut style = theme["style"].as_object().cloned().unwrap_or_default();
        for (key, value) in overrides {
            style.insert(key.clone(), value.clone());
        }
        themes.push(convert_theme(name, dark, &style));
    }
    if themes.is_empty() {
        anyhow::bail!("no themes in file");
    }
    Ok(serde_json::to_string(&json!({
        "name": set["name"].as_str().unwrap_or("Zed"),
        "author": set["author"],
        "themes": themes,
    }))?)
}

fn convert_theme(name: &str, dark: bool, style: &Map<String, Value>) -> Value {
    let get = |keys: &[&str]| -> Option<Value> {
        keys.iter()
            .find_map(|key| style.get(*key).filter(|v| v.is_string()).cloned())
    };
    let player = style["players"]
        .as_array()
        .and_then(|players| players.first())
        .cloned()
        .unwrap_or(Value::Null);
    let accent = get(&["text.accent", "border.focused"]);
    let background = get(&["editor.background", "background"]);
    let surface = get(&["panel.background", "surface.background", "background"]);
    let elevated = get(&[
        "elevated_surface.background",
        "surface.background",
        "background",
    ]);
    let text = get(&["text", "editor.foreground"]);
    let muted_text = get(&["text.muted", "text.placeholder"]);
    let border = get(&["border"]);
    let border_variant = get(&["border.variant", "border"]);
    let element = get(&["element.background", "surface.background"]);
    let element_hover = get(&["element.hover", "ghost_element.hover"]);
    let element_active = get(&["element.active", "element.selected"]);
    let element_selected = get(&["element.selected", "element.active"]);
    let ghost_hover = get(&["ghost_element.hover", "element.hover"]);
    let success = get(&["created", "success"]);
    let danger = get(&["deleted", "error"]);
    let warning = get(&["modified", "warning"]);
    let info = get(&["info", "text.accent"]);
    let mut colors = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            colors.insert(key.to_string(), value);
        }
    };
    put("background", background.clone());
    put("foreground", text.clone());
    put("border", border.clone());
    put("input.border", border_variant.clone());
    put("ring", get(&["border.focused", "text.accent"]));
    put("accent.background", element_hover.clone());
    put("accent.foreground", text.clone());
    put("muted.background", element.clone());
    put("muted.foreground", muted_text.clone());
    put("popover.background", elevated.clone());
    put("popover.foreground", text.clone());
    put("secondary.background", element.clone());
    put("secondary.hover.background", element_hover.clone());
    put("secondary.active.background", element_active.clone());
    put("secondary.foreground", text.clone());
    put("primary.background", accent.clone());
    put("primary.foreground", background.clone());
    put("list.background", surface.clone());
    put("list.hover.background", ghost_hover.clone());
    put("list.active.background", element_selected.clone());
    put(
        "list.active.border",
        get(&["border.focused", "text.accent"]),
    );
    put("list.even.background", surface.clone());
    put("selection.background", player.get("selection").cloned());
    put("sidebar.background", surface.clone());
    put("sidebar.border", border.clone());
    put("sidebar.foreground", text.clone());
    put("sidebar.accent.background", ghost_hover.clone());
    put("sidebar.accent.foreground", text.clone());
    put("sidebar.primary.background", accent.clone());
    put(
        "title_bar.background",
        get(&["title_bar.background", "background"]),
    );
    put("title_bar.border", border.clone());
    put(
        "status_bar.background",
        get(&["status_bar.background", "background"]),
    );
    put("status_bar.border", border.clone());
    put(
        "tab_bar.background",
        get(&["tab_bar.background", "panel.background"]),
    );
    put(
        "tab.background",
        get(&["tab.inactive_background", "tab_bar.background"]),
    );
    put(
        "tab.active.background",
        get(&["tab.active_background", "editor.background"]),
    );
    put("tab.active.foreground", text.clone());
    put("tab.foreground", muted_text.clone());
    put(
        "group_box.background",
        get(&["surface.background", "panel.background"]),
    );
    put("success.background", success.clone());
    put("success.foreground", background.clone());
    put("danger.background", danger.clone());
    put("danger.foreground", background.clone());
    put("warning.background", warning.clone());
    put("warning.foreground", background.clone());
    put("info.background", info.clone());
    put("info.foreground", background.clone());
    put("link", accent.clone());
    put("link.hover", get(&["link_text.hover", "text.accent"]));
    put("caret", player.get("cursor").cloned());
    put("scrollbar.background", Some(json!("#00000000")));
    put(
        "scrollbar.thumb.background",
        get(&["scrollbar.thumb.background"]),
    );
    put(
        "scrollbar.thumb.hover.background",
        get(&[
            "scrollbar.thumb.hover_background",
            "scrollbar.thumb.background",
        ]),
    );
    put("drop_target.background", get(&["drop_target.background"]));
    put("base.red", get(&["terminal.ansi.red"]));
    put("base.green", get(&["terminal.ansi.green"]));
    put("base.yellow", get(&["terminal.ansi.yellow"]));
    put("base.blue", get(&["terminal.ansi.blue"]));
    put("base.magenta", get(&["terminal.ansi.magenta"]));
    put("base.cyan", get(&["terminal.ansi.cyan"]));
    put("base.red.light", get(&["terminal.ansi.bright_red"]));
    put("base.green.light", get(&["terminal.ansi.bright_green"]));
    put("base.yellow.light", get(&["terminal.ansi.bright_yellow"]));
    put("base.blue.light", get(&["terminal.ansi.bright_blue"]));
    put("base.magenta.light", get(&["terminal.ansi.bright_magenta"]));
    put("base.cyan.light", get(&["terminal.ansi.bright_cyan"]));

    let mut highlight = Map::new();
    for (key, value) in style {
        if key.starts_with("editor.") || key == "syntax" || key.starts_with("players") {
            highlight.insert(key.clone(), value.clone());
        }
        let status_key = key.split('.').next().unwrap_or(key);
        if matches!(
            status_key,
            "conflict"
                | "created"
                | "deleted"
                | "error"
                | "hidden"
                | "hint"
                | "ignored"
                | "info"
                | "modified"
                | "predictive"
                | "renamed"
                | "success"
                | "unreachable"
                | "warning"
        ) {
            highlight.insert(key.clone(), value.clone());
        }
    }
    if !highlight.contains_key("editor.foreground")
        && let Some(text) = &text
    {
        highlight.insert("editor.foreground".into(), text.clone());
    }
    json!({
        "name": name,
        "mode": if dark { "dark" } else { "light" },
        "colors": Value::Object(colors),
        "highlight": Value::Object(highlight),
    })
}

pub fn normalize_name(name: &str) -> String {
    name.to_ascii_lowercase()
        .replace(" - no italics", "")
        .replace("no italics", "")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_zed_themes_convert() -> Result<()> {
        for text in BUNDLED {
            let converted = convert_theme_set(text, &Map::new())?;
            let value: Value = serde_json::from_str(&converted)?;
            assert!(!value["themes"].as_array().unwrap().is_empty());
            let first = &value["themes"][0];
            assert!(first["colors"]["background"].is_string());
            assert!(first["highlight"]["syntax"].is_object());
        }
        Ok(())
    }

    #[test]
    fn names_normalize() {
        assert_eq!(
            normalize_name("Kanagawa Wave - No Italics"),
            "kanagawa wave"
        );
        assert_eq!(normalize_name("One Dark"), "one dark");
    }
}
