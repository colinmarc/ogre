//! Per-file syntax language overrides and in-place Markdown previews.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    diff::{DiffFile, DiffSide},
    h_flex,
    highlighter::Language,
    menu::{DropdownMenu as _, PopupMenuItem},
    text::TextView,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, Context, IntoElement, ParentElement as _, SharedString, Styled as _,
    WeakEntity, div, prelude::FluentBuilder as _, px,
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
pub(super) fn file_text(file: &DiffFile) -> (String, bool) {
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
        let unpreview = !still_markdown && self.markdown_previews.remove(&path);
        self.diff.update(cx, |state, cx| {
            let anchor = state.top_visible_line(DiffSide::Modified);
            state.set_files(files, cx);
            if unpreview {
                state.set_file_collapsed(&path, false, cx);
            }
            if let Some(anchor) = anchor
                && state.has_line(&anchor)
            {
                state.scroll_to_line(anchor, cx);
            }
        });
        cx.notify();
    }

    /// Shows `path` rendered as Markdown in place of its code, or shows its
    /// code again if it is already previewed.
    pub fn toggle_markdown_preview_for(&mut self, path: SharedString, cx: &mut Context<Self>) {
        let previewing = !self.markdown_previews.remove(&path);
        if previewing {
            self.markdown_previews.insert(path.clone());
        }
        self.diff.update(cx, |state, cx| {
            state.set_file_collapsed(&path, previewing, cx);
            if previewing {
                state.scroll_to_file(&path, cx);
            }
        });
        cx.notify();
    }

    /// The command: toggles the preview of the selected file when it is
    /// Markdown.
    pub fn toggle_markdown_preview(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected_file.clone() else {
            return;
        };
        let is_markdown = self
            .diff
            .read(cx)
            .files()
            .iter()
            .any(|file| *file.path() == path && file.language().as_ref() == MARKDOWN);
        if is_markdown || self.markdown_previews.contains(&path) {
            self.toggle_markdown_preview_for(path, cx);
        } else {
            cx.emit(ReviewEvent::Notify(
                "The selected file isn't Markdown. Set its language to Markdown to preview it."
                    .into(),
            ));
        }
    }

    /// The text of each previewed file, and whether it is only an excerpt.
    /// Forgets previews whose file was expanded, by the user or by a jump to
    /// one of its lines, or that left the diff.
    pub(super) fn markdown_preview_texts(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Arc<HashMap<SharedString, (SharedString, bool)>> {
        let state = self.diff.read(cx);
        let mut texts = HashMap::new();
        self.markdown_previews.retain(|path| {
            let file = state.files().iter().find(|file| file.path() == path);
            match file {
                Some(file) if state.is_file_collapsed(path) => {
                    let (text, partial) = file_text(file);
                    texts.insert(path.clone(), (text.into(), partial));
                    true
                }
                _ => false,
            }
        });
        Arc::new(texts)
    }
}

/// Prefix of the annotation IDs that carry Markdown previews.
pub(super) const PREVIEW_PREFIX: &str = "markdown-preview-";

/// A file's rendered Markdown, shown beneath its header in place of its code.
pub(super) fn render_markdown_preview(
    path: &SharedString,
    text: &SharedString,
    partial: bool,
    full_context: bool,
    cx: &App,
) -> AnyElement {
    v_flex()
        .w_full()
        .bg(cx.theme().background)
        .border_b_1()
        .border_color(cx.theme().border)
        .when(partial, |this| {
            this.child(
                div()
                    .px_4()
                    .py_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(if full_context {
                        "Showing only the lines included in this diff."
                    } else {
                        "Showing only the lines included in the diff while the full file loads…"
                    }),
            )
        })
        .child(
            div().px_6().py_4().text_sm().child(
                TextView::markdown(
                    SharedString::from(format!("{PREVIEW_PREFIX}{path}")),
                    text.clone(),
                )
                .selectable(true),
            ),
        )
        .into_any_element()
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
