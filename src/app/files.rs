use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, h_flex, scroll::Scrollbar,
    tooltip::Tooltip, v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, uniform_list,
};

use super::review::Review;
use crate::format::{count, split_path};
use crate::model::{ChangedFile, FileStatus};
use crate::session::{FileViewState, ViewedFiles};

#[derive(Clone)]
enum Row {
    Directory(SharedString),
    File(ChangedFile),
}

struct FileMarks {
    viewed: ViewedFiles,
    comments: HashMap<String, (usize, usize)>,
    drafts: HashSet<String>,
    since: HashSet<String>,
}

fn rows_for(files: &[ChangedFile]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut current: Option<&str> = None;
    for file in files {
        let (directory, _) = split_path(&file.path);
        if current != Some(directory) {
            current = Some(directory);
            rows.push(Row::Directory(if directory.is_empty() {
                "/".into()
            } else {
                directory.to_string().into()
            }));
        }
        rows.push(Row::File(file.clone()));
    }
    rows
}

impl Review {
    pub fn file_row_index(&self, path: &str) -> Option<usize> {
        rows_for(self.files())
            .iter()
            .position(|row| matches!(row, Row::File(file) if file.path == path))
    }

    pub fn render_files(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let files = self.files().to_vec();
        let rows: Arc<Vec<Row>> = Arc::new(rows_for(&files));
        let selected = self.selected_file.clone();
        let mut comments = HashMap::<String, (usize, usize)>::new();
        for thread in self.threads.iter() {
            let entry = comments.entry(thread.path.clone()).or_default();
            entry.0 += 1;
            if !thread.resolved {
                entry.1 += 1;
            }
        }
        for draft in self.drafts.iter() {
            comments.entry(draft.path.clone()).or_default().0 += 1;
        }
        let marks = Arc::new(FileMarks {
            viewed: self.viewed.clone(),
            comments,
            drafts: self.drafts.iter().map(|d| d.path.clone()).collect(),
            since: self
                .since
                .as_ref()
                .map(|s| s.files.iter().map(|f| f.path.clone()).collect())
                .unwrap_or_default(),
        });
        let focused = self.files_focus.is_focused(window) && window.last_input_was_keyboard();
        let entity = cx.entity().downgrade();
        let (additions, deletions) = files
            .iter()
            .fold((0, 0), |(a, d), f| (a + f.additions, d + f.deletions));
        let viewed_count = marks.viewed.count(&files);
        let muted = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h_9()
                    .flex_none()
                    .px_3()
                    .gap_2()
                    .text_xs()
                    .text_color(muted)
                    .child(
                        div()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(count(files.len(), "file")),
                    )
                    .child(counts(additions, deletions, cx))
                    .child(div().flex_1())
                    .when(self.shown.is_none(), |this| {
                        this.child(format!("{viewed_count} of {} viewed", files.len()))
                    }),
            )
            .child(
                div()
                    .id("review-files")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .track_focus(&self.files_focus)
                    .key_context("OgreList")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.files_focus.focus(window, cx)),
                    )
                    .child(
                        uniform_list("review-file-rows", rows.len(), move |range, _, cx| {
                            range
                                .map(|ix| match &rows[ix] {
                                    Row::Directory(directory) => h_flex()
                                        .h_7()
                                        .items_end()
                                        .pb_1()
                                        .px_3()
                                        .gap_1()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(
                                            Icon::new(IconName::Folder).xsmall().text_color(
                                                cx.theme().muted_foreground.opacity(0.7),
                                            ),
                                        )
                                        .child(div().truncate().min_w_0().child(directory.clone()))
                                        .into_any_element(),
                                    Row::File(file) => render_file_row(
                                        file,
                                        selected.as_ref().is_some_and(|s| s.as_ref() == file.path),
                                        focused,
                                        &marks,
                                        entity.clone(),
                                        cx,
                                    ),
                                })
                                .collect()
                        })
                        .size_full()
                        .track_scroll(&self.files_scroll),
                    )
                    .child(Scrollbar::vertical(&self.files_scroll)),
            )
            .into_any_element()
    }
}

fn render_file_row(
    file: &ChangedFile,
    selected: bool,
    focused: bool,
    marks: &FileMarks,
    entity: gpui_kit::WeakEntity<Review>,
    cx: &mut App,
) -> AnyElement {
    let path = SharedString::from(file.path.clone());
    let (_, name) = split_path(&file.path);
    let view_state = marks.viewed.state(file);
    let is_viewed = view_state == FileViewState::Viewed;
    let stale = view_state == FileViewState::ChangedSinceViewed;
    let (total, unresolved) = marks.comments.get(&file.path).copied().unwrap_or((0, 0));
    let has_draft = marks.drafts.contains(&file.path);
    let changed_since = marks.since.contains(&file.path);
    let muted = cx.theme().muted_foreground;
    let tooltip = match &file.previous_path {
        Some(previous) => format!("{previous} → {}", file.path),
        None => file.path.clone(),
    };
    h_flex()
        .id(path.clone())
        .h_7()
        .w_full()
        .pl_6()
        .pr_3()
        .gap_2()
        .min_w_0()
        .text_sm()
        .rounded_sm()
        .when(selected, |this| this.bg(cx.theme().list_active))
        .when(focused && selected, |this| {
            this.border_l_2()
                .border_color(cx.theme().list_active_border)
        })
        .hover(|this| this.bg(cx.theme().list_hover))
        .cursor_pointer()
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(
            div()
                .flex_none()
                .size_2()
                .rounded_full()
                .bg(status_color(file.status, cx)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(if is_viewed {
                    muted
                } else {
                    cx.theme().foreground
                })
                .child(name.to_string()),
        )
        .when(changed_since, |this| {
            this.child(
                div()
                    .flex_none()
                    .size_1p5()
                    .rounded_full()
                    .bg(cx.theme().primary),
            )
        })
        .when(total > 0, |this| {
            this.child(
                h_flex()
                    .flex_none()
                    .gap_0p5()
                    .text_xs()
                    .text_color(if has_draft {
                        cx.theme().primary
                    } else if unresolved > 0 {
                        muted
                    } else {
                        muted.opacity(0.6)
                    })
                    .child(Icon::new(gpui_kit::assets::IconName::MessageSquare).xsmall())
                    .child(format!("{total}")),
            )
        })
        .child(if file.is_binary() {
            div()
                .flex_none()
                .text_xs()
                .text_color(muted)
                .child("binary")
                .into_any_element()
        } else {
            counts(file.additions, file.deletions, cx)
        })
        .child(
            div()
                .flex_none()
                .w_3p5()
                .flex()
                .justify_center()
                .child(if is_viewed {
                    Icon::new(IconName::Check)
                        .xsmall()
                        .text_color(cx.theme().success)
                        .into_any_element()
                } else if stale {
                    Icon::new(IconName::CircleAlert)
                        .xsmall()
                        .text_color(cx.theme().warning)
                        .into_any_element()
                } else {
                    div().into_any_element()
                }),
        )
        .on_click(move |_, window, cx| {
            let path = path.clone();
            let _ = entity.update(cx, |this, cx| this.scroll_to_path(&path, window, cx));
        })
        .into_any_element()
}

pub fn counts(additions: u64, deletions: u64, cx: &App) -> AnyElement {
    h_flex()
        .flex_none()
        .gap_1()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .child(
            div()
                .text_color(if additions > 0 {
                    cx.theme().success
                } else {
                    cx.theme().muted_foreground.opacity(0.5)
                })
                .child(format!("+{additions}")),
        )
        .child(
            div()
                .text_color(if deletions > 0 {
                    cx.theme().danger
                } else {
                    cx.theme().muted_foreground.opacity(0.5)
                })
                .child(format!("−{deletions}")),
        )
        .into_any_element()
}

pub fn status_color(status: FileStatus, cx: &App) -> Hsla {
    match status {
        FileStatus::Added => cx.theme().success,
        FileStatus::Removed => cx.theme().danger,
        FileStatus::Renamed | FileStatus::Copied => cx.theme().info,
        FileStatus::Modified | FileStatus::Changed => cx.theme().warning,
        FileStatus::Unchanged => cx.theme().muted_foreground,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::file;

    #[test]
    fn files_are_grouped_under_directory_rows() {
        let files = [
            "Cargo.toml",
            "src/a.rs",
            "src/b.rs",
            "src/app/c.rs",
            "src/d.rs",
        ]
        .map(|path| file(path, FileStatus::Modified));
        let rows: Vec<String> = rows_for(&files)
            .into_iter()
            .map(|row| match row {
                Row::Directory(name) => format!("[{name}]"),
                Row::File(file) => file.path,
            })
            .collect();
        assert_eq!(
            rows,
            [
                "[/]",
                "Cargo.toml",
                "[src]",
                "src/a.rs",
                "src/b.rs",
                "[src/app]",
                "src/app/c.rs",
                "[src]",
                "src/d.rs",
            ]
        );
        assert!(rows_for(&[]).is_empty());
    }
}
