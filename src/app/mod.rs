mod activity;
mod comment_list;
mod comments;
mod dock;
mod files;
mod header;
mod hover_card;
mod http;
mod inbox_view;
mod loading;
mod lsp_view;
mod menus;
mod palette;
mod peek;
mod reactions;
mod review;
mod revisions;
mod search;
mod servers;
mod submit;
mod syntax;
mod theming;
mod workspace;

use gpui_kit::component::TitleBar;
use gpui_kit::{
    AppContext as _, AssetSource, KeyBinding, TaskExt as _, WindowBounds, WindowOptions, px, size,
};

use crate::github::Client;
use crate::model::PullRef;
use crate::store::Store;

pub use workspace::Workspace;

/// Declares every action once, along with the name it goes by in the `[keys]`
/// section of the config file.
macro_rules! ogre_actions {
    ($($action:ident => $name:literal),* $(,)?) => {
        gpui_kit::actions!(ogre, [$($action),*]);

        /// Each action's type name and config name.
        #[cfg(test)]
        const ACTIONS: &[(&str, &str)] = &[$((stringify!($action), $name)),*];

        pub fn action_named(name: &str) -> Option<Box<dyn gpui_kit::Action>> {
            match name {
                $($name => Some(Box::new($action)),)*
                _ => None,
            }
        }
    };
}

ogre_actions! {
    Quit => "quit",
    CommandPalette => "command_palette",
    ToggleSidebar => "toggle_sidebar",
    ToggleZen => "toggle_zen",
    ShowInbox => "show_inbox",
    ShowFiles => "show_files",
    ShowComments => "show_comments",
    ShowCommits => "show_commits",
    ShowActivity => "show_activity",
    NextFile => "next_file",
    PreviousFile => "previous_file",
    NextChange => "next_change",
    PreviousChange => "previous_change",
    NextThread => "next_thread",
    PreviousThread => "previous_thread",
    NextCommit => "next_commit",
    PreviousCommit => "previous_commit",
    ToggleViewed => "toggle_viewed",
    CommentOnSelection => "comment_on_selection",
    SplitMode => "split_mode",
    UnifiedMode => "unified_mode",
    ToggleWrap => "toggle_wrap",
    ToggleLineNumbers => "toggle_line_numbers",
    ToggleHeader => "toggle_header",
    ToggleMarkdownPreview => "toggle_markdown_preview",
    ExpandContext => "expand_context",
    CollapseContext => "collapse_context",
    ContextThree => "context_three",
    ContextTen => "context_ten",
    ContextAll => "context_all",
    InlineWords => "inline_words",
    InlineCharacters => "inline_characters",
    InlineLines => "inline_lines",
    Refresh => "refresh",
    Find => "find",
    SubmitReview => "submit_review",
    SubmitApprove => "submit_approve",
    SubmitRequestChanges => "submit_request_changes",
    DiscardReview => "discard_review",
    MarkAllSeen => "mark_all_seen",
    MarkInboxRead => "mark_inbox_read",
    IgnorePull => "ignore_pull",
    ToggleIgnoredPulls => "toggle_ignored_pulls",
    ToggleSinceLastVisit => "toggle_since_last_visit",
    ToggleRebased => "toggle_rebased",
    OpenInBrowser => "open_in_browser",
    CopyPullUrl => "copy_pull_url",
    StartLanguageServer => "start_language_server",
    ShowLanguageServerLog => "show_language_server_log",
    GoToDefinition => "go_to_definition",
    FindReferences => "find_references",
    ShowHover => "show_hover",
    ClosePeek => "close_peek",
    Back => "back",
    FocusDiff => "focus_diff",
    Escape => "escape",
    CloseReview => "close_review",
    OpenConfig => "open_config",
    LightAppearance => "light_appearance",
    DarkAppearance => "dark_appearance",
    SystemAppearance => "system_appearance",
    ListUp => "list_up",
    ListDown => "list_down",
    ListConfirm => "list_confirm",
}

pub const CONTEXT: &str = "Ogre";
const SUBMIT_CONTEXT: &str = "Ogre || OgreSubmit";
const TYPING: &str = "Ogre && !Input && !Command";

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        GitPullRequest,
        GitPullRequestDraft,
        GitPullRequestClosed,
        GitMerge,
        GitCommitHorizontal,
        GitBranch,
        GitCompareArrows,
        MessageSquare,
        MessageSquareReply,
        MessageSquareDot,
        MessageSquarePlus,
        MessagesSquare,
        MessageSquareText,
        Reply,
        Send,
        Pencil,
        Trash,
        ListTree,
        FileDiff,
        Columns2,
        Rows2,
        Circle,
        CircleDot,
        Locate,
        Code,
        CheckCheck,
        SquareCheck,
        Command,
        CornerDownLeft,
        ArrowUpRight,
        Crosshair,
        Zap,
        Hash,
        X,
        Flag,
        Bug,
        Link,
        Sparkles,
        Layers,
        ListChecks,
        BookOpen,
        FaceSlightlySmilingPlus,
        ThumbsUp,
        ThumbsDown,
        FaceGrinning,
        PartyPopper,
        FaceSlightlyFrowning,
        Heart,
        Rocket,
        Eye,
    ]
);

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<gpui_kit::SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

const DEFAULT_KEYS: &[(&str, &str)] = &[
    ("primary-q", "quit"),
    ("primary-shift-p", "command_palette"),
    ("primary-k", "command_palette"),
    ("primary-b", "toggle_sidebar"),
    ("primary-\\", "toggle_zen"),
    ("primary-1", "show_inbox"),
    ("primary-2", "show_files"),
    ("primary-3", "show_comments"),
    ("primary-4", "show_commits"),
    ("primary-5", "show_activity"),
    ("primary-f", "find"),
    ("primary-r", "refresh"),
    ("primary-w", "close_review"),
    ("primary-shift-enter", "submit_review"),
    ("primary-shift-a", "submit_approve"),
    ("primary-shift-x", "submit_request_changes"),
    ("primary-shift-o", "open_in_browser"),
    ("primary-shift-c", "copy_pull_url"),
    ("primary-shift-l", "start_language_server"),
    ("primary-shift-r", "mark_inbox_read"),
    ("primary-shift-v", "toggle_markdown_preview"),
    ("primary-,", "open_config"),
    ("primary-[", "back"),
    ("escape", "escape"),
    ("]", "next_file"),
    ("[", "previous_file"),
    ("n", "next_change"),
    ("shift-n", "previous_change"),
    ("j", "next_thread"),
    ("k", "previous_thread"),
    ("v", "toggle_viewed"),
    ("c", "comment_on_selection"),
    ("s", "split_mode"),
    ("u", "unified_mode"),
    ("w", "toggle_wrap"),
    ("x", "expand_context"),
    ("shift-x", "collapse_context"),
    ("h", "toggle_header"),
    ("i", "show_hover"),
    ("shift-d", "toggle_since_last_visit"),
    ("}", "next_commit"),
    ("{", "previous_commit"),
    ("g d", "go_to_definition"),
    ("g r", "find_references"),
    ("f12", "go_to_definition"),
    ("shift-f12", "find_references"),
];

const LIST_KEYS: &[(&str, &str)] = &[
    ("up", "list_up"),
    ("down", "list_down"),
    ("k", "list_up"),
    ("j", "list_down"),
    ("enter", "list_confirm"),
    ("backspace", "ignore_pull"),
];

fn keystroke_context(keystroke: &str) -> &'static str {
    let last = keystroke.split(' ').next_back().unwrap_or(keystroke);
    let has_modifier = ["cmd-", "ctrl-", "alt-", "primary-", "secondary-"]
        .iter()
        .any(|m| last.contains(m));
    let single_key = last.trim_start_matches("shift-").chars().count() == 1;
    if !has_modifier && single_key {
        TYPING
    } else {
        CONTEXT
    }
}

fn binding(
    keystroke: &str,
    action: Box<dyn gpui_kit::Action>,
    context: &str,
    cx: &gpui_kit::App,
) -> Result<KeyBinding, gpui_kit::InvalidKeystrokeError> {
    let predicate = gpui_kit::KeyBindingContextPredicate::parse(context)
        .expect("valid context")
        .into();
    KeyBinding::load(keystroke, action, Some(predicate), false, None, cx)
}

fn bind_keys(config: &crate::config::Config, cx: &mut gpui_kit::App) {
    let primary = if cx.platform_info().is_mac() {
        "cmd-"
    } else {
        "ctrl-"
    };
    let mut keys: Vec<(String, String)> = DEFAULT_KEYS
        .iter()
        .map(|(k, a)| (k.to_string(), a.to_string()))
        .collect();
    for (keystroke, action) in &config.keys {
        keys.retain(|(k, _)| k != keystroke);
        if !action.is_empty() {
            keys.push((keystroke.clone(), action.clone()));
        }
    }
    let mut bindings = Vec::new();
    for (keystroke, name) in &keys {
        let Some(action) = action_named(name) else {
            log::warn!("unknown action {name:?} for key {keystroke:?}");
            continue;
        };
        let keystroke = keystroke
            .replace("primary-", primary)
            .replace("secondary-", primary);
        let context = if name.starts_with("submit_") {
            SUBMIT_CONTEXT
        } else {
            keystroke_context(&keystroke)
        };
        match binding(&keystroke, action, context, cx) {
            Ok(binding) => bindings.push(binding),
            Err(error) => log::warn!("invalid key {keystroke:?}: {error:?}"),
        }
    }
    for (keystroke, name) in LIST_KEYS {
        if let Some(action) = action_named(name)
            && let Ok(binding) = binding(keystroke, action, "OgreList", cx)
        {
            bindings.push(binding);
        }
    }
    cx.bind_keys(bindings);
}

pub struct Settings {
    pub config: crate::config::Config,
    pub appearance: std::cell::Cell<crate::config::Appearance>,
}

impl gpui_kit::Global for Settings {}

/// Whether the driver is running the app in the background, where the window
/// should stay off screen: it still renders, takes driver input and can be
/// captured, but never covers what the user is working in. Setting
/// `GPUI_KIT_DRIVER_FOREGROUND` shows it as usual.
fn driven_offscreen() -> bool {
    let var = |name| std::env::var(name).unwrap_or_default();
    cfg!(all(feature = "driver", debug_assertions))
        && !var("GPUI_KIT_DRIVER").trim().is_empty()
        && !matches!(
            var("GPUI_KIT_DRIVER_FOREGROUND").trim(),
            "1" | "true" | "yes" | "on"
        )
}

pub fn run(client: Client, store: Store, config: crate::config::Config, initial: Option<PullRef>) {
    let app = gpui_kit::application().with_assets(Assets);
    // The system hands over `ogre://` links here, both the one that launched
    // the app and those opened while it runs.
    let (links_tx, mut links) = futures::channel::mpsc::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        links_tx.unbounded_send(urls).ok();
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        cx.set_http_client(http::UreqClient::new());
        dock::set_icon();
        dock::set_name();
        let resolved = theming::install(&config, cx);
        if let Some(note) = &resolved.note {
            log::warn!("{note}");
        }
        log::info!("themes: light={} dark={}", resolved.light, resolved.dark);
        bind_keys(&config, cx);
        menus::install(cx);
        cx.set_global(Settings {
            config,
            appearance: std::cell::Cell::new(resolved.appearance),
        });
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1500.), px(940.)), cx)),
            window_min_size: Some(size(px(960.), px(600.))),
            app_id: Some("dev.colinmarc.ogre".into()),
            show: !driven_offscreen(),
            ..TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| Workspace::new(client, store, initial, window, cx))
        });
        cx.spawn(async move |cx| {
            use futures::StreamExt as _;

            let (window, workspace) = opened.await?;
            while let Some(urls) = links.next().await {
                for url in urls {
                    let reference = match url.parse::<PullRef>() {
                        Ok(reference) => reference,
                        Err(error) => {
                            log::warn!("ignoring the link {url:?}: {error:#}");
                            continue;
                        }
                    };
                    cx.update(|cx| {
                        if !driven_offscreen() {
                            cx.activate(true);
                        }
                        window.update(cx, |_, window, cx| {
                            if !driven_offscreen() {
                                window.activate_window();
                            }
                            workspace.update(cx, |workspace, cx| {
                                workspace.open_pull(reference, window, cx)
                            });
                        })
                    })?;
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn snake_case(name: &str) -> String {
        let mut out = String::new();
        for c in name.chars() {
            if c.is_uppercase() && !out.is_empty() {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        }
        out
    }

    #[test]
    fn actions_are_named_after_their_type() {
        for (action, name) in ACTIONS {
            assert_eq!(snake_case(action), *name);
        }
    }

    #[test]
    fn every_action_can_be_bound_by_name() {
        let names: HashSet<&str> = ACTIONS.iter().map(|(_, name)| *name).collect();
        assert_eq!(names.len(), ACTIONS.len(), "duplicate action name");
        for name in &names {
            assert!(action_named(name).is_some(), "{name}");
        }
        assert!(action_named("no_such_action").is_none());
        assert!(action_named("").is_none());
    }

    #[test]
    fn default_keys_name_real_actions() {
        for (keystroke, name) in DEFAULT_KEYS.iter().chain(LIST_KEYS) {
            assert!(
                action_named(name).is_some(),
                "{keystroke} is bound to {name}"
            );
        }
    }

    #[test]
    fn default_keys_are_bound_once() {
        let mut seen = HashSet::new();
        for (keystroke, _) in DEFAULT_KEYS {
            assert!(seen.insert(keystroke), "{keystroke} is bound twice");
        }
    }

    #[test]
    fn bare_keys_are_ignored_while_typing() {
        for keystroke in ["n", "]", "shift-n", "}", "g d"] {
            assert_eq!(keystroke_context(keystroke), TYPING, "{keystroke}");
        }
        for keystroke in [
            "cmd-k",
            "ctrl-shift-p",
            "primary-[",
            "escape",
            "f12",
            "shift-f12",
            "alt-x",
        ] {
            assert_eq!(keystroke_context(keystroke), CONTEXT, "{keystroke}");
        }
    }
}
