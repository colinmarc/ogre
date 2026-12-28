use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
    command::{Command, CommandGroup, CommandItem, CommandState},
    h_flex,
    kbd::Kbd,
};
use gpui_kit::{
    Action, AnyElement, App, AppContext as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, WeakEntity, Window, div, prelude::FluentBuilder as _,
};

use super::review::Review;
use super::workspace::Workspace;
use super::*;
use crate::inbox::InboxEntry;

enum Target {
    Action(Box<dyn Action>),
    File(SharedString),
    Pull(crate::model::PullRef),
    Theme(SharedString),
}

struct Entry {
    label: SharedString,
    detail: Option<SharedString>,
    keywords: Vec<SharedString>,
    icon: Option<Icon>,
    target: Target,
}

fn command(label: &str, action: impl Action, keywords: &[&str]) -> Entry {
    Entry {
        label: label.into(),
        detail: None,
        keywords: keywords
            .iter()
            .map(|k| SharedString::from(k.to_string()))
            .collect(),
        icon: None,
        target: Target::Action(Box::new(action)),
    }
}

fn commands(has_review: bool) -> Vec<Entry> {
    let mut entries = Vec::new();
    if has_review {
        entries.extend([
            command("Submit review…", SubmitReview, &["comment", "finish"]),
            command("Approve…", SubmitApprove, &["submit", "lgtm"]),
            command(
                "Request changes…",
                SubmitRequestChanges,
                &["submit", "block"],
            ),
            command(
                "Discard pending review…",
                DiscardReview,
                &["abandon", "delete drafts", "clear comments"],
            ),
            command("Find in diff and comments", Find, &["search", "grep"]),
            command(
                "Comment on selected lines",
                CommentOnSelection,
                &["annotate", "note"],
            ),
            command("Next file", NextFile, &[]),
            command("Previous file", PreviousFile, &[]),
            command("Next change", NextChange, &["hunk"]),
            command("Previous change", PreviousChange, &["hunk"]),
            command("Next comment thread", NextThread, &["discussion"]),
            command("Previous comment thread", PreviousThread, &["discussion"]),
            command(
                "Toggle file viewed",
                ToggleViewed,
                &["seen", "done", "reviewed"],
            ),
            command(
                "Show only changes since your last visit",
                ToggleSinceLastVisit,
                &["interdiff", "new", "force push", "what changed"],
            ),
            command("Next commit", NextCommit, &["revision", "step"]),
            command(
                "Toggle rebased changes in force-push diffs",
                ToggleRebased,
                &["noise", "upstream", "merge"],
            ),
            command("Previous commit", PreviousCommit, &["revision", "step"]),
            command("Split diff", SplitMode, &["side by side", "two columns"]),
            command("Unified diff", UnifiedMode, &["inline", "one column"]),
            command("Toggle soft wrap", ToggleWrap, &["long lines"]),
            command("Toggle line numbers", ToggleLineNumbers, &[]),
            command(
                "Toggle Markdown preview",
                ToggleMarkdownPreview,
                &["render", "readme", "docs"],
            ),
            command(
                "Expand all context",
                ExpandContext,
                &["unchanged lines", "whole file"],
            ),
            command("Collapse context", CollapseContext, &["unchanged lines"]),
            command(
                "Toggle description",
                ToggleHeader,
                &["body", "pull request header"],
            ),
            command("Go to definition", GoToDefinition, &["lsp", "jump"]),
            command("Find references", FindReferences, &["lsp", "usages"]),
            command(
                "Show hover documentation",
                ShowHover,
                &["lsp", "docs", "type"],
            ),
            command(
                "Restart language servers",
                StartLanguageServer,
                &["lsp", "start", "rust-analyzer", "gopls"],
            ),
            command(
                "Show language server log",
                ShowLanguageServerLog,
                &["lsp", "stderr", "errors"],
            ),
            command("Close peek", ClosePeek, &["definition", "references"]),
            command("Back", Back, &["previous location", "history"]),
            command(
                "Mark everything as seen",
                MarkAllSeen,
                &["read", "clear new"],
            ),
            command("Open in browser", OpenInBrowser, &["github", "web"]),
            command("Copy pull request URL", CopyPullUrl, &["link", "clipboard"]),
            command("Focus diff", FocusDiff, &[]),
        ]);
    }
    entries.extend([
        command("Refresh", Refresh, &["reload", "fetch"]),
        command("Show inbox", ShowInbox, &["pull requests", "list"]),
        command(
            "Ignore selected pull request",
            IgnorePull,
            &["dismiss", "hide", "review requested", "unignore"],
        ),
        command(
            "Toggle ignored pull requests",
            ToggleIgnoredPulls,
            &["show hidden", "unignore"],
        ),
        command("Show files", ShowFiles, &["changed files", "tree"]),
        command(
            "Show comments",
            ShowComments,
            &["threads", "notes", "conversation", "discussion"],
        ),
        command(
            "Show activity",
            ShowActivity,
            &["timeline", "history", "pushes"],
        ),
        command(
            "Show commits",
            ShowCommits,
            &["revisions", "force pushes", "merge"],
        ),
        command("Toggle sidebar", ToggleSidebar, &["panel", "hide"]),
        command(
            "Toggle focus mode",
            ToggleZen,
            &["zen", "distraction free", "hide chrome"],
        ),
        command("Mark inbox as read", MarkInboxRead, &["unread", "clear"]),
        command("Appearance: light", LightAppearance, &["theme"]),
        command("Appearance: dark", DarkAppearance, &["theme"]),
        command(
            "Appearance: follow system",
            SystemAppearance,
            &["theme", "auto"],
        ),
        command(
            "Open settings file",
            OpenConfig,
            &["config", "preferences", "keybindings"],
        ),
        command("Close pull request", CloseReview, &["inbox", "back"]),
        command("Quit", Quit, &["exit"]),
    ]);
    entries
}

pub fn open(
    workspace: WeakEntity<Workspace>,
    review: Option<WeakEntity<Review>>,
    files: Vec<SharedString>,
    pulls: Vec<InboxEntry>,
    window: &mut Window,
    cx: &mut App,
) {
    let mut sections: Vec<(SharedString, Vec<Entry>)> = Vec::new();
    sections.push(("Commands".into(), commands(review.is_some())));
    if !files.is_empty() {
        let entries = files
            .into_iter()
            .map(|path| {
                let (directory, name) = crate::format::split_path(&path);
                Entry {
                    label: SharedString::from(name.to_string()),
                    detail: (!directory.is_empty())
                        .then(|| SharedString::from(directory.to_string())),
                    keywords: vec![path.clone()],
                    icon: Some(Icon::new(IconName::FileText)),
                    target: Target::File(path),
                }
            })
            .collect();
        sections.push(("Files".into(), entries));
    }
    if !pulls.is_empty() {
        let entries = pulls
            .into_iter()
            .map(|entry| Entry {
                label: entry.pull.title.clone().into(),
                detail: Some(SharedString::from(format!(
                    "{} · {}",
                    entry.pull.reference, entry.pull.author
                ))),
                keywords: vec![
                    entry.pull.reference.to_string().into(),
                    entry.pull.author.clone().into(),
                ],
                icon: Some(Icon::new(gpui_kit::assets::IconName::GitPullRequest)),
                target: Target::Pull(entry.pull.reference.clone()),
            })
            .collect();
        sections.push(("Pull requests".into(), entries));
    }
    let themes = super::theming::theme_names(cx)
        .into_iter()
        .map(|(name, dark)| Entry {
            label: name.clone(),
            detail: Some(if dark { "dark".into() } else { "light".into() }),
            keywords: vec!["theme".into()],
            icon: Some(Icon::new(gpui_kit::assets::IconName::Palette)),
            target: Target::Theme(name),
        })
        .collect();
    sections.push(("Themes".into(), themes));
    let sections = Rc::new(sections);
    let state = cx.new(|cx| CommandState::new(window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let state = state.clone();
        let sections = sections.clone();
        let workspace = workspace.clone();
        let review = review.clone();
        dialog
            .close_button(false)
            .overlay_closable(true)
            .p_0()
            .w(gpui_kit::px(640.))
            .content(move |content, _, _| {
                let mut palette = Command::new(&state)
                    .large()
                    .bordered(false)
                    .placeholder("Type a command, file or pull request…")
                    .highlight_matches(true)
                    .max_h(gpui_kit::rems(28.));
                for (section_ix, (title, entries)) in sections.iter().enumerate() {
                    let mut group = CommandGroup::new().label(title.clone());
                    for (row_ix, entry) in entries.iter().enumerate() {
                        let sections = sections.clone();
                        let item = CommandItem::new()
                            .label(entry.label.clone())
                            .keywords(entry.keywords.iter().cloned())
                            .child(move |window, cx| {
                                let entry = &sections[section_ix].1[row_ix];
                                render_row(entry, window, cx)
                            });
                        group = group.item(item);
                    }
                    palette = palette.group(group);
                }
                let sections = sections.clone();
                let workspace = workspace.clone();
                let review = review.clone();
                content.child(palette.on_confirm(move |index, window, cx| {
                    window.close_dialog(cx);
                    let Some((_, entries)) = sections.get(index.section) else {
                        return;
                    };
                    let Some(entry) = entries.get(index.row) else {
                        return;
                    };
                    match &entry.target {
                        Target::Action(action) => {
                            let action = action.boxed_clone();
                            let _ = workspace.update(cx, |workspace, cx| {
                                workspace.dispatch(action.as_ref(), window, cx)
                            });
                        }
                        Target::File(path) => {
                            if let Some(review) = &review {
                                let path = path.clone();
                                let _ = review.update(cx, |review, cx| {
                                    review.scroll_to_path(&path, window, cx)
                                });
                            }
                        }
                        Target::Pull(reference) => {
                            let reference = reference.clone();
                            let _ = workspace.update(cx, |workspace, cx| {
                                workspace.open_pull(reference, window, cx)
                            });
                        }
                        Target::Theme(name) => {
                            super::theming::select_theme(name, cx);
                        }
                    }
                }))
            })
    });
}

fn render_row(entry: &Entry, window: &mut Window, cx: &mut App) -> AnyElement {
    let kbd = match &entry.target {
        Target::Action(action) => Kbd::binding_for_action(action.as_ref(), Some(CONTEXT), window),
        _ => None,
    };
    h_flex()
        .w_full()
        .gap_2()
        .min_w_0()
        .when_some(entry.icon.clone(), |this, icon| {
            this.child(icon.small().text_color(cx.theme().muted_foreground))
        })
        .child(div().flex_none().child(entry.label.clone()))
        .when_some(entry.detail.clone(), |this, detail| {
            this.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(detail),
            )
        })
        .when(entry.detail.is_none(), |this| this.child(div().flex_1()))
        .when_some(kbd, |this, kbd| this.child(kbd))
        .into_any_element()
}
