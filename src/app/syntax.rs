//! Per-file syntax language overrides and the Markdown preview pane.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    diff::{DiffFile, DiffSide},
    h_flex,
    highlighter::Language,
    menu::{DropdownMenu as _, PopupMenuItem},
    text::TextView,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, div,
    prelude::FluentBuilder as _, px,
};

use super::review::{Review, ReviewEvent};
use super::*;

pub const MARKDOWN: &str = "markdown";

/// Languages offered in the picker, as (highlighter name, display name),
/// sorted by display name with plain text first.
fn languages() -> Vec<(&'static str, &'static str)> {
    let mut languages: Vec<_> = Language::all()
        .map(|language| language.name())
        .filter(|name| !matches!(*name, "text" | "markdown_inline" | "jsdoc"))
        .map(|name| (name, display_name(name)))
        .collect();
    languages.sort_by_key(|(_, label)| label.to_lowercase());
    languages.insert(0, ("text", display_name("text")));
    languages
}

pub fn display_name(name: &str) -> &'static str {
    match name {
        "text" => "Plain Text",
        "astro" => "Astro",
        "bash" => "Shell",
        "c" => "C",
        "cmake" => "CMake",
        "csharp" => "C#",
        "cpp" => "C++",
        "css" => "CSS",
        "diff" => "Diff",
        "ejs" => "EJS",
        "elixir" => "Elixir",
        "erb" => "ERB",
        "go" => "Go",
        "graphql" => "GraphQL",
        "html" => "HTML",
        "java" => "Java",
        "javascript" => "JavaScript",
        "jsdoc" => "JSDoc",
        "json" => "JSON",
        "kotlin" => "Kotlin",
        "lua" => "Lua",
        "make" => "Makefile",
        "markdown" => "Markdown",
        "php" => "PHP",
        "proto" => "Protocol Buffers",
        "python" => "Python",
        "ruby" => "Ruby",
        "rust" => "Rust",
        "scala" => "Scala",
        "sql" => "SQL",
        "svelte" => "Svelte",
        "swift" => "Swift",
        "toml" => "TOML",
        "tsx" => "TSX",
        "typescript" => "TypeScript",
        "yaml" => "YAML",
        "zig" => "Zig",
        _ => "Other",
    }
}

/// The text of one side of a file as far as the diff supplies it, and
/// whether lines are missing because the diff only has excerpts.
fn file_text(file: &DiffFile) -> (String, bool) {
    let mut modified = Vec::new();
    let mut original = Vec::new();
    for (position, text) in file.source_lines() {
        match position.side() {
            DiffSide::Modified => modified.push((position.line(), text.clone())),
            DiffSide::Original => original.push((position.line(), text.clone())),
        }
    }
    let mut lines = if modified.is_empty() {
        original
    } else {
        modified
    };
    lines.sort_by_key(|(line, _)| *line);
    let partial = lines
        .iter()
        .enumerate()
        .any(|(ix, (line, _))| *line != ix + 1);
    let mut text = String::new();
    for (_, line) in &lines {
        text.push_str(line);
        text.push('\n');
    }
    (text, partial)
}

impl Review {
    /// The parsed files with the user's language choices applied.
    pub(super) fn with_language_overrides(&self, files: &[DiffFile]) -> Vec<DiffFile> {
        files
            .iter()
            .map(
                |file| match self.language_overrides.get(file.path().as_ref()) {
                    Some(language) => file.clone().with_language(language.clone()),
                    None => file.clone(),
                },
            )
            .collect()
    }

    /// The language each file would get without an override.
    pub(super) fn detected_languages(&self) -> Arc<HashMap<SharedString, SharedString>> {
        Arc::new(
            self.base_files
                .iter()
                .map(|file| (file.path().clone(), file.language()))
                .collect(),
        )
    }

    /// Sets (or with `None`, clears) the highlighting language for a file.
    pub fn set_language(
        &mut self,
        path: SharedString,
        language: Option<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let changed = match language {
            Some(language) => {
                self.language_overrides
                    .insert(path.to_string(), language.clone())
                    != Some(language)
            }
            None => self.language_overrides.remove(path.as_ref()).is_some(),
        };
        if !changed {
            return;
        }
        let files = self.with_language_overrides(&self.base_files);
        let still_markdown = files
            .iter()
            .any(|file| *file.path() == path && file.language().as_ref() == MARKDOWN);
        if self.markdown_preview.as_ref() == Some(&path) && !still_markdown {
            self.markdown_preview = None;
        }
        self.diff.update(cx, |state, cx| {
            let anchor = state.top_visible_line(DiffSide::Modified);
            state.set_files(files, cx);
            if let Some(anchor) = anchor
                && state.has_line(&anchor)
            {
                state.scroll_to_line(anchor, cx);
            }
        });
        cx.notify();
    }

    /// Opens the Markdown preview for `path`, or closes it if it already
    /// shows that file.
    pub fn toggle_markdown_preview_for(&mut self, path: SharedString, cx: &mut Context<Self>) {
        if self.markdown_preview.as_ref() == Some(&path) {
            self.markdown_preview = None;
        } else {
            self.markdown_preview = Some(path);
        }
        cx.notify();
    }

    /// The command: closes an open preview, or previews the selected file
    /// when it is Markdown.
    pub fn toggle_markdown_preview(&mut self, cx: &mut Context<Self>) {
        if self.markdown_preview.take().is_some() {
            cx.notify();
            return;
        }
        let Some(path) = self.selected_file.clone() else {
            return;
        };
        let is_markdown = self
            .diff
            .read(cx)
            .files()
            .iter()
            .any(|file| *file.path() == path && file.language().as_ref() == MARKDOWN);
        if is_markdown {
            self.markdown_preview = Some(path);
            cx.notify();
        } else {
            cx.emit(ReviewEvent::Notify(
                "The selected file isn't Markdown. Set its language to Markdown to preview it."
                    .into(),
            ));
        }
    }

    pub(super) fn render_markdown_preview(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let path = self.markdown_preview.clone()?;
        let file = self
            .diff
            .read(cx)
            .files()
            .iter()
            .find(|file| *file.path() == path)
            .cloned();
        let (_, name) = super::format::split_path(&path);
        let body = match file {
            Some(file) => {
                let (text, partial) = file_text(&file);
                v_flex()
                    .when(partial, |this| {
                        this.child(
                            div()
                                .px_4()
                                .py_2()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .border_b_1()
                                .border_color(cx.theme().border)
                                .child(if self.full_context {
                                    "Showing only the lines included in this diff."
                                } else {
                                    "Showing only the lines included in the diff while the full file loads…"
                                }),
                        )
                    })
                    .child(
                        div().p_4().text_sm().child(
                            TextView::markdown(
                                SharedString::from(format!("markdown-preview-{path}")),
                                text,
                            )
                            .selectable(true),
                        ),
                    )
                    .into_any_element()
            }
            None => div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("This file isn't part of the current diff.")
                .into_any_element(),
        };
        Some(
            v_flex()
                .size_full()
                .min_w_0()
                .border_l_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .child(
                    h_flex()
                        .h_8()
                        .flex_none()
                        .px_3()
                        .gap_2()
                        .bg(cx.theme().secondary)
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            Icon::new(gpui_kit::assets::IconName::BookOpen)
                                .small()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .truncate()
                                .child(format!("Preview {name}")),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("markdown-preview-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .accessibility_label("Close preview")
                                .tooltip_with_action(
                                    "Close preview",
                                    &ToggleMarkdownPreview,
                                    Some(CONTEXT),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.markdown_preview = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("markdown-preview-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(body),
                )
                .into_any_element(),
        )
    }
}

/// The language picker and Markdown preview toggle in a file's header.
pub(super) fn render_file_controls(
    file: &DiffFile,
    detected: Option<SharedString>,
    overridden: bool,
    previewing: bool,
    review: WeakEntity<Review>,
    cx: &App,
) -> AnyElement {
    let path = file.path().clone();
    let language = file.language();
    let is_markdown = language.as_ref() == MARKDOWN;
    let detected = detected.unwrap_or_else(|| "text".into());
    let menu_review = review.clone();
    let menu_path = path.clone();
    let current = language.clone();
    h_flex()
        .gap_1()
        .when(is_markdown, |this| {
            let review = review.clone();
            let path = path.clone();
            this.child(
                Button::new(SharedString::from(format!("preview-{path}")))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(gpui_kit::assets::IconName::BookOpen))
                    .label("Preview")
                    .toggled(previewing)
                    .tooltip_with_action("Preview Markdown", &ToggleMarkdownPreview, Some(CONTEXT))
                    .on_click(move |_, _, cx| {
                        let _ = review.update(cx, |this, cx| {
                            this.toggle_markdown_preview_for(path.clone(), cx)
                        });
                    }),
            )
        })
        .child(
            Button::new(SharedString::from(format!("language-{path}")))
                .ghost()
                .xsmall()
                .label(display_name(&language))
                .text_color(if overridden {
                    cx.theme().foreground
                } else {
                    cx.theme().muted_foreground
                })
                .tooltip("Syntax highlighting language")
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    let item =
                        |label: SharedString, checked: bool, choice: Option<SharedString>| {
                            let review = menu_review.clone();
                            let path = menu_path.clone();
                            PopupMenuItem::new(label)
                                .checked(checked)
                                .on_click(move |_, _, cx| {
                                    let _ = review.update(cx, |this, cx| {
                                        this.set_language(path.clone(), choice.clone(), cx)
                                    });
                                })
                        };
                    let mut menu = menu.scrollable(true).max_h(px(420.)).item(item(
                        format!("Auto-detect ({})", display_name(&detected)).into(),
                        !overridden,
                        None,
                    ));
                    menu = menu.separator();
                    for (name, label) in languages() {
                        menu = menu.item(item(
                            label.into(),
                            overridden && current.as_ref() == name,
                            Some(name.into()),
                        ));
                    }
                    menu
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_text_reads_the_modified_side() {
        let patch = "--- a/README\n+++ b/README\n@@ -1,3 +1,3 @@\n # Title\n-old\n+new\n end\n";
        let file = DiffFile::parse(patch).unwrap().remove(0);
        assert_eq!(file_text(&file), ("# Title\nnew\nend\n".to_string(), false));
    }

    #[test]
    fn file_text_flags_excerpts() {
        let patch = "--- a/README\n+++ b/README\n@@ -5,2 +5,2 @@\n x\n-old\n+new\n";
        let file = DiffFile::parse(patch).unwrap().remove(0);
        assert_eq!(file_text(&file), ("x\nnew\n".to_string(), true));
    }

    #[test]
    fn markdown_is_offered() {
        assert!(languages().iter().any(|(name, _)| *name == MARKDOWN));
        assert_eq!(languages()[0].0, "text");
    }
}
