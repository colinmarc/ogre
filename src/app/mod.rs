mod comments;
mod conversation;
mod dock;
mod files;
mod format;
mod header;
mod http;
mod inbox_view;
mod loading;
mod lsp_view;
mod menus;
mod palette;
mod review;
mod revisions;
mod search;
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

gpui_kit::actions!(
    ogre,
    [
        Quit,
        CommandPalette,
        ToggleSidebar,
        ToggleZen,
        ShowInbox,
        ShowFiles,
        ShowConversation,
        NextFile,
        PreviousFile,
        NextChange,
        PreviousChange,
        NextThread,
        PreviousThread,
        ToggleViewed,
        CommentOnSelection,
        SplitMode,
        UnifiedMode,
        ToggleWrap,
        ToggleLineNumbers,
        ExpandContext,
        CollapseContext,
        Refresh,
        SubmitReview,
        MarkAllSeen,
        OpenInBrowser,
        CopyPullUrl,
        GoToDefinition,
        FindReferences,
        ShowHover,
        ClosePeek,
        Back,
        FocusDiff,
        Escape,
        ToggleHeader,
        LightAppearance,
        DarkAppearance,
        SystemAppearance,
        StartLanguageServer,
        InlineWords,
        InlineCharacters,
        InlineLines,
        ContextThree,
        ContextTen,
        ContextAll,
        ToggleSinceLastVisit,
        ListUp,
        ListDown,
        ListConfirm,
        MarkInboxRead,
        CloseReview,
        OpenConfig,
        SubmitApprove,
        SubmitRequestChanges,
        ShowCommits,
        NextCommit,
        PreviousCommit,
        Find,
        DiscardReview,
        IgnorePull,
        ToggleIgnoredPulls,
        ToggleRebased,
        ToggleMarkdownPreview,
    ]
);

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
    ("primary-3", "show_conversation"),
    ("primary-4", "show_commits"),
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

macro_rules! action_table {
    ($($name:literal => $action:ident),* $(,)?) => {
        pub fn action_named(name: &str) -> Option<Box<dyn gpui_kit::Action>> {
            match name {
                $($name => Some(Box::new($action)),)*
                _ => None,
            }
        }
    };
}

action_table! {
    "quit" => Quit,
    "command_palette" => CommandPalette,
    "toggle_sidebar" => ToggleSidebar,
    "toggle_zen" => ToggleZen,
    "show_inbox" => ShowInbox,
    "show_files" => ShowFiles,
    "show_conversation" => ShowConversation,
    "next_file" => NextFile,
    "previous_file" => PreviousFile,
    "next_change" => NextChange,
    "previous_change" => PreviousChange,
    "next_thread" => NextThread,
    "previous_thread" => PreviousThread,
    "toggle_viewed" => ToggleViewed,
    "comment_on_selection" => CommentOnSelection,
    "split_mode" => SplitMode,
    "unified_mode" => UnifiedMode,
    "toggle_wrap" => ToggleWrap,
    "toggle_line_numbers" => ToggleLineNumbers,
    "expand_context" => ExpandContext,
    "collapse_context" => CollapseContext,
    "refresh" => Refresh,
    "submit_review" => SubmitReview,
    "submit_approve" => SubmitApprove,
    "submit_request_changes" => SubmitRequestChanges,
    "mark_all_seen" => MarkAllSeen,
    "mark_inbox_read" => MarkInboxRead,
    "open_in_browser" => OpenInBrowser,
    "copy_pull_url" => CopyPullUrl,
    "go_to_definition" => GoToDefinition,
    "find_references" => FindReferences,
    "show_hover" => ShowHover,
    "close_peek" => ClosePeek,
    "back" => Back,
    "focus_diff" => FocusDiff,
    "escape" => Escape,
    "close_review" => CloseReview,
    "open_config" => OpenConfig,
    "toggle_header" => ToggleHeader,
    "light_appearance" => LightAppearance,
    "dark_appearance" => DarkAppearance,
    "system_appearance" => SystemAppearance,
    "start_language_server" => StartLanguageServer,
    "toggle_since_last_visit" => ToggleSinceLastVisit,
    "show_commits" => ShowCommits,
    "find" => Find,
    "ignore_pull" => IgnorePull,
    "toggle_rebased" => ToggleRebased,
    "toggle_markdown_preview" => ToggleMarkdownPreview,
    "toggle_ignored_pulls" => ToggleIgnoredPulls,
    "discard_review" => DiscardReview,
    "next_commit" => NextCommit,
    "previous_commit" => PreviousCommit,
    "list_up" => ListUp,
    "list_down" => ListDown,
    "list_confirm" => ListConfirm,
}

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

pub fn run(client: Client, store: Store, config: crate::config::Config, initial: Option<PullRef>) {
    gpui_kit::application().with_assets(Assets).run(move |cx| {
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
            ..TitleBar::window_options()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| Workspace::new(client, store, initial, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
