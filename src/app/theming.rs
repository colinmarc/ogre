use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use gpui_kit::{App, SharedString};

use crate::config::{Appearance, Config};
use crate::zed;

const FONTS: &[&[u8]] = &[
    include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSans-Italic.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSans-SemiBoldItalic.ttf"),
    include_bytes!("../../assets/fonts/Lilex-Regular.ttf"),
    include_bytes!("../../assets/fonts/Lilex-Italic.ttf"),
    include_bytes!("../../assets/fonts/Lilex-Bold.ttf"),
    include_bytes!("../../assets/fonts/Lilex-BoldItalic.ttf"),
];

const OGRE_THEME: &str = include_str!("theme.json");

pub const KIT_THEMES: &[&str] = &[
    include_str!("../../assets/themes/adventure.json"),
    include_str!("../../assets/themes/alduin.json"),
    include_str!("../../assets/themes/asciinema.json"),
    include_str!("../../assets/themes/aurora.json"),
    include_str!("../../assets/themes/ayu.json"),
    include_str!("../../assets/themes/catppuccin.json"),
    include_str!("../../assets/themes/everforest.json"),
    include_str!("../../assets/themes/fahrenheit.json"),
    include_str!("../../assets/themes/flexoki.json"),
    include_str!("../../assets/themes/gruvbox.json"),
    include_str!("../../assets/themes/harper.json"),
    include_str!("../../assets/themes/hybrid.json"),
    include_str!("../../assets/themes/jellybeans.json"),
    include_str!("../../assets/themes/kibble.json"),
    include_str!("../../assets/themes/macos-classic.json"),
    include_str!("../../assets/themes/mellifluous.json"),
    include_str!("../../assets/themes/molokai.json"),
    include_str!("../../assets/themes/solarized.json"),
    include_str!("../../assets/themes/spaceduck.json"),
    include_str!("../../assets/themes/tokyonight.json"),
    include_str!("../../assets/themes/twilight.json"),
];

pub struct Resolved {
    pub light: SharedString,
    pub dark: SharedString,
    pub appearance: Appearance,
    pub note: Option<String>,
}

pub fn install(config: &Config, cx: &mut App) -> Resolved {
    if let Err(error) = cx.text_system().add_fonts(
        FONTS
            .iter()
            .map(|bytes| std::borrow::Cow::Borrowed(*bytes))
            .collect(),
    ) {
        log::warn!("loading bundled fonts failed: {error:#}");
    }
    let zed = config.theme.zed.then(zed::settings).flatten();
    let overrides = zed
        .as_ref()
        .map(|z| z.overrides.clone())
        .unwrap_or_default();
    {
        let registry = ThemeRegistry::global_mut(cx);
        let mut load = |text: &str, what: &str| {
            if let Err(error) = registry.load_themes_from_str(text) {
                log::warn!("loading {what} failed: {error:#}");
            }
        };
        load(OGRE_THEME, "the ogre theme");
        for text in KIT_THEMES {
            load(text, "a bundled theme");
        }
        for text in zed::BUNDLED {
            match zed::convert_theme_set(text, &overrides) {
                Ok(converted) => load(&converted, "a bundled zed theme"),
                Err(error) => log::warn!("converting a bundled zed theme failed: {error:#}"),
            }
        }
        for path in zed::installed_theme_files() {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            match zed::convert_theme_set(&text, &overrides) {
                Ok(converted) => load(&converted, &path.display().to_string()),
                Err(error) => log::warn!("converting {} failed: {error:#}", path.display()),
            }
        }
        for path in crate::config::user_theme_files() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                load(&text, &path.display().to_string());
            }
        }
    }

    let mut note = None;
    let mut resolve =
        |requested: Option<&String>, zed_name: Option<&String>, fallback: &str, cx: &App| {
            let registry = ThemeRegistry::global(cx);
            let find = |name: &str| -> Option<Rc<ThemeConfig>> {
                let wanted = zed::normalize_name(name);
                registry
                    .themes()
                    .iter()
                    .find(|(key, _)| zed::normalize_name(key) == wanted)
                    .map(|(_, theme)| theme.clone())
            };
            if let Some(name) = requested {
                if let Some(theme) = find(name) {
                    return theme;
                }
                note = Some(format!("Theme {name:?} not found; using {fallback}"));
            } else if let Some(name) = zed_name {
                if let Some(theme) = find(name) {
                    return theme;
                }
                note = Some(format!(
                    "Zed theme {name:?} isn't installed; using {fallback}"
                ));
            }
            find(fallback).expect("bundled ogre theme is registered")
        };
    let light = resolve(
        config.theme.light.as_ref(),
        zed.as_ref().and_then(|z| z.light.as_ref()),
        "Ogre Light",
        cx,
    );
    let dark = resolve(
        config.theme.dark.as_ref(),
        zed.as_ref().and_then(|z| z.dark.as_ref()),
        "Ogre Dark",
        cx,
    );

    let available: Vec<String> = cx
        .text_system()
        .all_font_names()
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let has_font = |name: &str| available.iter().any(|f| f == &name.to_ascii_lowercase());
    let pick_font = |ours: Option<&String>, zeds: Option<&String>, default: &str| -> SharedString {
        ours.filter(|f| has_font(f))
            .or(zeds.filter(|f| has_font(f)))
            .map(|f| SharedString::from(f.clone()))
            .unwrap_or_else(|| default.into())
    };
    let font_family = pick_font(
        config.theme.font_family.as_ref(),
        zed.as_ref().and_then(|z| z.ui_font_family.as_ref()),
        "IBM Plex Sans",
    );
    let mono_font_family = pick_font(
        config.theme.mono_font_family.as_ref(),
        zed.as_ref().and_then(|z| z.buffer_font_family.as_ref()),
        "Lilex",
    );
    let font_size = config
        .theme
        .font_size
        .or(zed.as_ref().and_then(|z| z.ui_font_size).map(|s| s - 1.))
        .unwrap_or(14.);
    let mono_font_size = config
        .theme
        .mono_font_size
        .or(zed
            .as_ref()
            .and_then(|z| z.buffer_font_size)
            .map(|s| s - 1.5))
        .unwrap_or(12.5);

    let with_fonts = |theme: Rc<ThemeConfig>| -> Rc<ThemeConfig> {
        let mut theme = (*theme).clone();
        theme.font_family = Some(font_family.clone());
        theme.mono_font_family = Some(mono_font_family.clone());
        theme.font_size = Some(font_size);
        theme.mono_font_size = Some(mono_font_size);
        if theme.radius.is_none() {
            theme.radius = Some(6);
        }
        if theme.radius_lg.is_none() {
            theme.radius_lg = Some(10);
        }
        Rc::new(theme)
    };
    let light = with_fonts(light);
    let dark = with_fonts(dark);
    let resolved = Resolved {
        light: light.name.clone(),
        dark: dark.name.clone(),
        appearance: match config.theme.appearance {
            Appearance::System => zed
                .as_ref()
                .and_then(|z| z.appearance)
                .unwrap_or(Appearance::System),
            other => other,
        },
        note,
    };
    Theme::update(cx, |theme| {
        theme.light_theme = light;
        theme.dark_theme = dark;
    });
    apply_appearance(resolved.appearance, cx);
    resolved
}

pub fn apply_appearance(appearance: Appearance, cx: &mut App) {
    match appearance {
        Appearance::System => Theme::sync_system_appearance(None, cx),
        Appearance::Light => Theme::change(ThemeMode::Light, None, cx),
        Appearance::Dark => Theme::change(ThemeMode::Dark, None, cx),
    }
}

pub fn select_theme(name: &str, cx: &mut App) -> bool {
    let Some(theme) = ThemeRegistry::global(cx).themes().get(name).cloned() else {
        return false;
    };
    let current = Theme::global(cx);
    let (font_family, mono_font_family, font_size, mono_font_size) = (
        current.font_family.clone(),
        current.mono_font_family.clone(),
        current.font_size,
        current.mono_font_size,
    );
    let mut config = (*theme).clone();
    config.font_family = Some(font_family);
    config.mono_font_family = Some(mono_font_family);
    config.font_size = Some(f32::from(font_size));
    config.mono_font_size = Some(f32::from(mono_font_size));
    let mode = config.mode;
    let config = Rc::new(config);
    Theme::update(cx, |theme| {
        if mode.is_dark() {
            theme.dark_theme = config;
        } else {
            theme.light_theme = config;
        }
    });
    Theme::change(mode, None, cx);
    true
}

pub fn theme_names(cx: &App) -> Vec<(SharedString, bool)> {
    ThemeRegistry::global(cx)
        .sorted_themes()
        .into_iter()
        .map(|theme| (theme.name.clone(), theme.mode.is_dark()))
        .collect()
}
