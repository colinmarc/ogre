use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};

use super::comments::avatar;
use super::files::counts;
use super::format::{relative, short_sha};
use super::review::{Review, ReviewEvent};
use crate::model::ChangedFile;
use crate::session::{self, Revision, RevisionDiff};

impl Review {
    pub fn revisions(&self) -> Vec<Revision> {
        let Some(loaded) = &self.loaded else {
            return Vec::new();
        };
        let mut revisions: Vec<Revision> = loaded
            .pull
            .commits
            .iter()
            .enumerate()
            .map(|(index, commit)| Revision::Commit {
                index,
                commit: commit.clone(),
            })
            .collect();
        if let Some(from) = &loaded.visit.previous_head_sha
            && *from != loaded.pull.head_sha
            && self
                .since
                .as_ref()
                .is_none_or(|since| !since.files.is_empty())
        {
            revisions.push(Revision::SinceLastVisit { from: from.clone() });
        }
        for push in loaded.pull.force_pushes.iter().rev() {
            revisions.push(Revision::ForcePush(push.clone()));
        }
        revisions
    }

    pub fn show_revision(
        &mut self,
        revision: Revision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(head) = self.head_sha().map(str::to_string) else {
            return;
        };
        if self.revision.as_ref() == Some(&revision) {
            return;
        }
        let Some((from, to)) = revision.range(&head) else {
            cx.emit(ReviewEvent::Notify(
                "That commit has no parent to compare with".into(),
            ));
            return;
        };
        if self.editor.is_some() {
            cx.emit(ReviewEvent::Notify(
                "Finish or cancel your comment first".into(),
            ));
            return;
        }
        self.lsp.dismiss_hover(cx);
        self.revision = Some(revision.clone());
        self.selected_file = None;
        self.diff
            .update(cx, |state, cx| state.set_selected_lines(None, cx));
        match self
            .revision_cache
            .get(&(from.clone(), to.clone()))
            .cloned()
        {
            Some(diff) => self.install_revision(&revision, diff, cx),
            None => {
                self.revision_loading = true;
                self.revision_files = Arc::default();
                self.replace_diff("", None, cx);
                cx.emit(ReviewEvent::Status(format!(
                    "Comparing {}…",
                    revision.title()
                )));
                self.load_revision(revision.clone(), from, to, true, cx);
            }
        }
        self.prefetch_neighbours(&revision, cx);
        self.focus_diff(window, cx);
        cx.notify();
    }

    pub fn exit_revision(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.revision.is_none() {
            return;
        }
        self.show_full_diff(cx);
        self.selected_file = self.pull_files().first().map(|f| f.path.clone().into());
        cx.emit(ReviewEvent::Status("Showing the full pull request".into()));
        self.focus_diff(window, cx);
        cx.notify();
    }

    pub fn toggle_rebased(&mut self, cx: &mut Context<Self>) {
        self.show_rebased = !self.show_rebased;
        if let (Some(revision), Some(diff)) = (self.revision.clone(), self.revision_diff.clone())
            && diff.without_rebased.is_some()
        {
            self.install_revision(&revision, diff, cx);
        }
        cx.notify();
    }

    pub(super) fn rebased_decorations(
        &self,
        cx: &Context<Self>,
    ) -> Vec<gpui_kit::component::diff::DiffDecoration> {
        if !self.show_rebased {
            return Vec::new();
        }
        let Some(diff) = &self.revision_diff else {
            return Vec::new();
        };
        let wash = cx.theme().background.opacity(0.6);
        diff.rebased
            .iter()
            .map(|range| {
                gpui_kit::component::diff::DiffDecoration::new(
                    gpui_kit::component::diff::DiffLineRange::new(
                        range.path.clone(),
                        super::review::diff_side(range.side),
                        range.start,
                        range.end,
                    ),
                )
                .with_background(wash)
            })
            .collect()
    }

    pub(super) fn show_full_diff(&mut self, cx: &mut Context<Self>) {
        self.revision = None;
        self.revision_loading = false;
        self.revision_files = Arc::default();
        self.revision_diff = None;
        let patch = if self.full_context {
            session::full_patch(self.pull_files(), &self.sources)
        } else {
            crate::diffgen::patch_from_github(self.pull_files())
        };
        self.replace_diff(&patch, None, cx);
    }

    pub fn step_commit(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        let commits = self
            .loaded
            .as_ref()
            .map(|loaded| loaded.pull.commits.clone())
            .unwrap_or_default();
        if commits.is_empty() {
            return;
        }
        let current = match &self.revision {
            Some(Revision::Commit { index, .. }) => Some(*index),
            _ => None,
        };
        let next = match (current, direction > 0) {
            (None, true) => Some(0),
            (None, false) => Some(commits.len() - 1),
            (Some(index), true) => (index + 1 < commits.len()).then_some(index + 1),
            (Some(index), false) => index.checked_sub(1),
        };
        match next {
            Some(index) => self.show_revision(
                Revision::Commit {
                    index,
                    commit: commits[index].clone(),
                },
                window,
                cx,
            ),
            None => self.exit_revision(window, cx),
        }
    }

    pub fn move_revision(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        let revisions = self.revisions();
        let current = self
            .revision
            .as_ref()
            .and_then(|current| revisions.iter().position(|r| r == current))
            .map(|ix| ix + 1)
            .unwrap_or(0);
        let next = current
            .saturating_add_signed(direction)
            .min(revisions.len());
        if next == 0 {
            self.exit_revision(window, cx);
        } else {
            self.show_revision(revisions[next - 1].clone(), window, cx);
        }
    }

    fn prefetch_neighbours(&mut self, revision: &Revision, cx: &mut Context<Self>) {
        let Revision::Commit { index, .. } = revision else {
            return;
        };
        let Some(head) = self.head_sha().map(str::to_string) else {
            return;
        };
        let commits = self
            .loaded
            .as_ref()
            .map(|loaded| loaded.pull.commits.clone())
            .unwrap_or_default();
        for neighbour in [index.checked_sub(1), Some(index + 1)]
            .into_iter()
            .flatten()
        {
            let Some(commit) = commits.get(neighbour) else {
                continue;
            };
            let revision = Revision::Commit {
                index: neighbour,
                commit: commit.clone(),
            };
            if let Some((from, to)) = revision.range(&head) {
                self.load_revision(revision, from, to, false, cx);
            }
        }
    }

    fn load_revision(
        &mut self,
        revision: Revision,
        from: String,
        to: String,
        show: bool,
        cx: &mut Context<Self>,
    ) {
        let key = (from.clone(), to.clone());
        if self.revision_cache.contains_key(&key) || !self.revision_inflight.insert(key.clone()) {
            return;
        }
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        let client = self.client.clone();
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let listed = {
                let (client, loaded, revision, from, to) = (
                    client.clone(),
                    loaded.clone(),
                    revision.clone(),
                    from.clone(),
                    to.clone(),
                );
                cx.background_spawn(async move {
                    session::revision_files(
                        &client,
                        &loaded.pull.reference.repo_slug(),
                        &loaded,
                        &revision,
                        &from,
                        &to,
                    )
                })
                .await
            };
            let (files, upstream) = match listed {
                Ok(listing) => (listing.files, listing.upstream),
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.revision_inflight.remove(&key);
                        this.revision_failed(&revision, error, cx);
                    });
                    return;
                }
            };
            if show
                && files
                    .iter()
                    .any(|file| file.patch.as_ref().is_some_and(|p| !p.is_empty()))
            {
                let preview = Arc::new(RevisionDiff {
                    patch: crate::diffgen::patch_from_github(&files),
                    files: files.clone(),
                    ..RevisionDiff::default()
                });
                let _ = this.update(cx, |this, cx| {
                    if this.generation == generation && this.revision.as_ref() == Some(&revision) {
                        this.install_revision(&revision, preview, cx);
                        this.revision_loading = true;
                    }
                });
            }
            let computed = {
                let (client, slug, from, to) = (
                    client.clone(),
                    loaded.pull.reference.repo_slug(),
                    from.clone(),
                    to.clone(),
                );
                cx.background_spawn(async move {
                    session::revision_diff(&client, &slug, &from, &to, &files, upstream)
                })
                .await
            };
            let _ = this.update(cx, |this, cx| {
                this.revision_inflight.remove(&key);
                if this.generation != generation {
                    return;
                }
                match computed {
                    Ok(diff) => {
                        let diff = Arc::new(diff);
                        this.revision_cache.insert(key, diff.clone());
                        if this.revision.as_ref() == Some(&revision) {
                            this.install_revision(&revision, diff, cx);
                        }
                    }
                    Err(error) => this.revision_failed(&revision, error, cx),
                }
            });
        })
        .detach();
    }

    fn revision_failed(
        &mut self,
        revision: &Revision,
        error: anyhow::Error,
        cx: &mut Context<Self>,
    ) {
        log::warn!("comparing {}: {error:#}", revision.title());
        if self.revision.as_ref() == Some(revision) {
            self.revision_loading = false;
            cx.emit(ReviewEvent::Notify(format!("Comparing failed: {error:#}")));
            cx.notify();
        }
    }

    fn install_revision(
        &mut self,
        revision: &Revision,
        diff: Arc<RevisionDiff>,
        cx: &mut Context<Self>,
    ) {
        self.revision_loading = false;
        match (&diff.without_rebased, self.show_rebased) {
            (Some((files, patch)), false) => {
                self.revision_files = Arc::new(files.clone());
                self.replace_diff(patch, None, cx);
            }
            _ => {
                self.revision_files = Arc::new(diff.files.clone());
                self.replace_diff(&diff.patch, None, cx);
            }
        }
        self.revision_diff = Some(diff.clone());
        if self.selected_file.is_none() {
            self.selected_file = diff.files.first().map(|f| f.path.clone().into());
        }
        cx.emit(ReviewEvent::Status(format!(
            "Showing {} · {} file{}",
            revision.title(),
            diff.files.len(),
            if diff.files.len() == 1 { "" } else { "s" }
        )));
        cx.notify();
    }

    pub fn render_revision_banner(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let revision = self.revision.clone()?;
        let head = self.head_sha()?.to_string();
        let (from, to) = revision.range(&head)?;
        let primary = cx.theme().primary;
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let commit_count = self
            .loaded
            .as_ref()
            .map(|loaded| loaded.pull.commits.len())
            .unwrap_or(0);
        let (icon, label): (Icon, String) = match &revision {
            Revision::Commit { index, .. } => (
                Icon::new(gpui_kit::assets::IconName::GitCommitHorizontal),
                format!("Commit {} of {commit_count}", index + 1),
            ),
            Revision::Push { .. } => (
                Icon::new(gpui_kit::assets::IconName::GitCommitHorizontal),
                "Push".into(),
            ),
            Revision::ForcePush(_) => (
                Icon::new(gpui_kit::assets::IconName::Zap),
                "Force-push".into(),
            ),
            Revision::SinceLastVisit { .. } => (
                Icon::new(gpui_kit::assets::IconName::GitCompareArrows),
                "Since your last visit".into(),
            ),
        };
        let detail = match &revision {
            Revision::Commit { commit, .. } => commit.headline.clone(),
            Revision::Push { author, count, .. } => {
                format!(
                    "{count} commit{} by {author}",
                    if *count == 1 { "" } else { "s" }
                )
            }
            Revision::ForcePush(push) => format!("by {} {}", push.actor, relative(push.at)),
            Revision::SinceLastVisit { .. } => String::new(),
        };
        let (additions, deletions) = self
            .revision_files
            .iter()
            .fold((0, 0), |(a, d), f: &ChangedFile| {
                (a + f.additions, d + f.deletions)
            });
        let is_commit = matches!(revision, Revision::Commit { .. });
        Some(
            h_flex()
                .h_9()
                .flex_none()
                .px_4()
                .gap_3()
                .text_sm()
                .bg(primary.opacity(0.08))
                .border_b_1()
                .border_color(primary.opacity(0.35))
                .child(icon.small().text_color(primary))
                .child(
                    div()
                        .flex_none()
                        .font_semibold()
                        .text_color(primary)
                        .child(label),
                )
                .when(!detail.is_empty(), |this| {
                    this.child(div().min_w_0().truncate().child(detail))
                })
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .text_xs()
                        .font_family(mono)
                        .text_color(muted)
                        .child(short_sha(&from).to_string())
                        .child("→")
                        .child(if to == head {
                            "head".to_string()
                        } else {
                            short_sha(&to).to_string()
                        }),
                )
                .child(if self.revision_loading {
                    h_flex()
                        .flex_none()
                        .gap_1p5()
                        .text_xs()
                        .text_color(muted)
                        .child(super::loading::small("revision-comparing", cx))
                        .child("Comparing…")
                        .into_any_element()
                } else if self.revision_files.is_empty() {
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child("No file content changed")
                        .into_any_element()
                } else {
                    h_flex()
                        .flex_none()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .child(format!(
                            "{} file{}",
                            self.revision_files.len(),
                            if self.revision_files.len() == 1 {
                                ""
                            } else {
                                "s"
                            }
                        ))
                        .child(counts(additions, deletions, cx))
                        .into_any_element()
                })
                .child(div().flex_1())
                .when_some(
                    self.revision_diff
                        .as_ref()
                        .filter(|diff| diff.rebased_lines > 0)
                        .map(|diff| diff.rebased_lines),
                    |this, rebased| {
                        this.child(
                            Button::new("toggle-rebased")
                                .ghost()
                                .xsmall()
                                .icon(gpui_kit::assets::IconName::GitMerge)
                                .label(if self.show_rebased {
                                    format!(
                                        "Hide {rebased} rebased line{}",
                                        if rebased == 1 { "" } else { "s" }
                                    )
                                } else {
                                    format!(
                                        "{rebased} rebased line{} hidden",
                                        if rebased == 1 { "" } else { "s" }
                                    )
                                })
                                .tooltip(if self.show_rebased {
                                    "Changes that also happened on the base branch are shown dimmed; click to hide them"
                                } else {
                                    "Changes that also happened on the base branch are hidden; click to show them dimmed"
                                })
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_rebased(cx))),
                        )
                    },
                )
                .when(is_commit || commit_count > 0, |this| {
                    this.child(
                        Button::new("revision-previous")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronLeft)
                            .accessibility_label("Previous commit")
                            .tooltip_with_action(
                                "Previous commit",
                                &super::PreviousCommit,
                                Some(super::CONTEXT),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.step_commit(-1, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("revision-next")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronRight)
                            .accessibility_label("Next commit")
                            .tooltip_with_action(
                                "Next commit",
                                &super::NextCommit,
                                Some(super::CONTEXT),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.step_commit(1, window, cx)),
                            ),
                    )
                })
                .child(
                    Button::new("revision-exit")
                        .outline()
                        .xsmall()
                        .label("Full diff")
                        .child(super::comments::kbd("escape"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.exit_revision(window, cx)),
                        ),
                )
                .into_any_element(),
        )
    }

    pub fn render_commits(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(loaded) = self.loaded.clone() else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let focused = self.commits_focus.is_focused(window) && window.last_input_was_keyboard();
        let revisions = self.revisions();
        let (additions, deletions) = loaded
            .files
            .iter()
            .fold((0, 0), |(a, d), f| (a + f.additions, d + f.deletions));
        let commit_count = loaded.pull.commits.len();
        let selected_row = |this: gpui_kit::Stateful<gpui_kit::Div>, selected: bool| {
            this.rounded_sm()
                .when(selected, |this| this.bg(cx.theme().list_active))
                .when(focused && selected, |this| {
                    this.border_l_2()
                        .border_color(cx.theme().list_active_border)
                })
                .hover(|this| this.bg(cx.theme().list_hover))
                .cursor_pointer()
        };
        let section = |label: &'static str| {
            h_flex()
                .h_7()
                .items_end()
                .pb_1()
                .px_3()
                .text_xs()
                .text_color(muted)
                .child(label)
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        rows.push(
            selected_row(
                h_flex()
                    .id("revision-full")
                    .h_7()
                    .mx_1()
                    .px_2()
                    .gap_2()
                    .text_sm(),
                self.revision.is_none(),
            )
            .child(
                Icon::new(gpui_kit::assets::IconName::GitCompareArrows)
                    .xsmall()
                    .text_color(muted),
            )
            .child(div().flex_1().min_w_0().truncate().child("All changes"))
            .child(div().flex_none().text_xs().text_color(muted).child(format!(
                "{commit_count} commit{}",
                if commit_count == 1 { "" } else { "s" }
            )))
            .child(counts(additions, deletions, cx))
            .on_click(cx.listener(|this, _, window, cx| this.exit_revision(window, cx)))
            .into_any_element(),
        );
        let mut in_commits = false;
        let mut in_revisions = false;
        for (ix, revision) in revisions.iter().enumerate() {
            let selected = self.revision.as_ref() == Some(revision);
            let id = gpui_kit::SharedString::from(format!("revision-{ix}"));
            let row =
                match revision {
                    Revision::Commit { commit, .. } => {
                        if !in_commits {
                            in_commits = true;
                            rows.push(section("Commits").into_any_element());
                        }
                        selected_row(
                            h_flex().id(id).h_7().mx_1().px_2().gap_2().text_sm(),
                            selected,
                        )
                        .child(avatar(&commit.author, commit.author_avatar.as_deref(), cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(commit.headline.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(muted)
                                .child(commit.short_sha().to_string()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(muted)
                                .child(relative(commit.date)),
                        )
                    }
                    Revision::SinceLastVisit { from } => {
                        if !in_revisions {
                            in_revisions = true;
                            rows.push(section("Revisions").into_any_element());
                        }
                        let files = self.since.as_ref().map(|since| since.files.len());
                        selected_row(
                            h_flex().id(id).h_7().mx_1().px_2().gap_2().text_sm(),
                            selected,
                        )
                        .child(
                            Icon::new(gpui_kit::assets::IconName::GitCompareArrows)
                                .xsmall()
                                .text_color(cx.theme().primary),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child("Since your last visit"),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(muted)
                                .child(format!("{} → head", short_sha(from))),
                        )
                        .when_some(files, |this, files| {
                            this.child(div().flex_none().text_xs().text_color(muted).child(
                                format!("{files} file{}", if files == 1 { "" } else { "s" }),
                            ))
                        })
                    }
                    Revision::ForcePush(push) => {
                        if !in_revisions {
                            in_revisions = true;
                            rows.push(section("Revisions").into_any_element());
                        }
                        selected_row(
                            h_flex().id(id).h_7().mx_1().px_2().gap_2().text_sm(),
                            selected,
                        )
                        .child(
                            Icon::new(gpui_kit::assets::IconName::Zap)
                                .xsmall()
                                .text_color(cx.theme().warning),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(push.actor.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(muted)
                                .child(format!(
                                    "{} → {}",
                                    short_sha(&push.before),
                                    short_sha(&push.after)
                                )),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(muted)
                                .child(relative(push.at)),
                        )
                    }
                    Revision::Push { .. } => continue,
                };
            let revision = revision.clone();
            rows.push(
                row.on_click(cx.listener(move |this, _, window, cx| {
                    this.show_revision(revision.clone(), window, cx)
                }))
                .into_any_element(),
            );
        }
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
                            .child(format!(
                                "{commit_count} commit{}",
                                if commit_count == 1 { "" } else { "s" }
                            )),
                    )
                    .child(div().flex_1())
                    .child(
                        h_flex().gap_1().child("head").child(
                            div()
                                .font_family(mono.clone())
                                .child(short_sha(&loaded.pull.head_sha).to_string()),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .id("review-commits")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_focus(&self.commits_focus)
                    .key_context("OgreList")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.commits_focus.focus(window, cx)),
                    )
                    .children(rows),
            )
            .into_any_element()
    }
}
