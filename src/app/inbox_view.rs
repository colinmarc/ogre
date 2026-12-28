use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState, MoveDown, MoveUp},
    scroll::Scrollbar,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, uniform_list,
};

use crate::format::{plural, relative};
use crate::github::Client;
use crate::inbox::{self, InboxEntry, InboxSection};
use crate::model::{PullRef, PullState};
use crate::store::Store;

pub enum InboxEvent {
    Open(PullRef),
    Notify(String),
    /// The list was fetched again.
    Refreshed,
}

#[derive(Clone)]
enum Row {
    Header(SharedString, usize),
    Pull(InboxEntry),
    /// A pull request the filter names that the list doesn't have.
    Goto(PullRef),
}

impl Row {
    fn reference(&self) -> Option<&PullRef> {
        match self {
            Row::Header(..) => None,
            Row::Pull(entry) => Some(&entry.pull.reference),
            Row::Goto(reference) => Some(reference),
        }
    }
}

pub struct InboxView {
    client: Client,
    store: Store,
    repo: Option<String>,
    sections: Vec<InboxSection>,
    show_ignored: bool,
    filter: Entity<InputState>,
    rows: Arc<Vec<Row>>,
    selected: Option<usize>,
    current: Option<PullRef>,
    loading: bool,
    error: Option<String>,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    _task: Task<()>,
    _subscription: Subscription,
}

impl EventEmitter<InboxEvent> for InboxView {}

impl Focusable for InboxView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl InboxView {
    pub fn new(
        client: Client,
        store: Store,
        repo: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter, or go to a number or link")
                .clean_on_escape()
        });
        let subscription = cx.subscribe(&filter, |this, _, event, cx| match event {
            InputEvent::Change => this.filter_changed(cx),
            InputEvent::PressEnter { .. } => this.open_selected(cx),
            _ => {}
        });
        let mut this = Self {
            client,
            store,
            repo,
            sections: Vec::new(),
            show_ignored: false,
            filter,
            rows: Arc::default(),
            selected: None,
            current: None,
            loading: false,
            error: None,
            focus_handle: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            _task: Task::ready(()),
            _subscription: subscription,
        };
        this.refresh(cx);
        this
    }

    pub fn set_current(&mut self, current: Option<PullRef>, cx: &mut Context<Self>) {
        self.current = current;
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// Fetches the list again, unless that is already under way. What is
    /// listed stays up until the new list arrives, and if it doesn't.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        let client = self.client.clone();
        let store = self.store.clone();
        let repo = self.repo.clone();
        self._task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { inbox::fetch(&client, &store, repo.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(sections) => {
                        this.sections = sections;
                        this.rebuild_rows(cx);
                        cx.emit(InboxEvent::Refreshed);
                    }
                    Err(error) => {
                        log::warn!("fetching the inbox failed: {error:#}");
                        this.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Puts the cursor in the filter field, with what's there selected so
    /// that typing starts a new search.
    pub fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |filter, cx| {
            filter.focus(window, cx);
            filter.select_all(window, cx);
        });
    }

    /// Whether the keyboard is in the list or in its filter field.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.is_focused(window)
            || self.filter.read(cx).focus_handle(cx).is_focused(window)
    }

    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        // The best match is the first one, not wherever the selection was.
        self.selected = None;
        self.rebuild_rows(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// The pull requests the inbox lists when nothing is filtered out.
    fn listed(&self) -> impl Iterator<Item = &InboxEntry> {
        self.sections
            .iter()
            .flat_map(|section| section.pulls.iter())
            .filter(|entry| self.show_ignored || !entry.ignored)
    }

    fn rebuild_rows(&mut self, cx: &App) {
        let query = self.filter.read(cx).value();
        let selected_ref = self.selected_reference().cloned();
        let previous_ix = self.selected;
        let mut rows = Vec::new();
        for section in &self.sections {
            let entries: Vec<&InboxEntry> = section
                .pulls
                .iter()
                .filter(|entry| self.show_ignored || !entry.ignored)
                .filter(|entry| entry.matches(&query))
                .collect();
            if entries.is_empty() {
                continue;
            }
            rows.push(Row::Header(section.title.clone().into(), entries.len()));
            for entry in entries {
                rows.push(Row::Pull(entry.clone()));
            }
        }
        // Whatever the filter names outright can be opened from here, listed
        // or not. A bare number goes below what it matches in the list.
        let destinations =
            inbox::destinations(&query, self.known_repos().iter().map(String::as_str));
        let exact = match destinations.as_slice() {
            [only] if query.trim().trim_start_matches('#').parse::<u64>().is_err() => {
                Some(only.clone())
            }
            _ => None,
        };
        let unlisted: Vec<Row> = destinations
            .into_iter()
            .filter(|reference| !rows.iter().any(|row| row.reference() == Some(reference)))
            .map(Row::Goto)
            .collect();
        if !unlisted.is_empty() {
            let header = Row::Header("Go to".into(), unlisted.len());
            if exact.is_some() {
                rows.splice(0..0, std::iter::once(header).chain(unlisted));
            } else {
                rows.push(header);
                rows.extend(unlisted);
            }
        }
        self.rows = Arc::new(rows);
        self.selected = selected_ref
            .and_then(|reference| self.position_of(&reference))
            .or_else(|| self.position_of(&exact?))
            .or_else(|| self.nearest_pull_row(previous_ix?))
            .or_else(|| self.first_pull_row());
    }

    /// The repositories a bare number could mean: the open pull request's,
    /// then the ones in the list.
    fn known_repos(&self) -> Vec<String> {
        self.repo
            .iter()
            .cloned()
            .chain(self.current.iter().map(PullRef::repo_slug))
            .chain(
                self.sections
                    .iter()
                    .flat_map(|section| section.pulls.iter())
                    .map(|entry| entry.pull.reference.repo_slug()),
            )
            .collect()
    }

    fn nearest_pull_row(&self, ix: usize) -> Option<usize> {
        let after = self.rows[ix.min(self.rows.len())..]
            .iter()
            .position(|row| row.reference().is_some())
            .map(|offset| ix.min(self.rows.len()) + offset);
        after.or_else(|| {
            self.rows[..ix.min(self.rows.len())]
                .iter()
                .rposition(|row| row.reference().is_some())
        })
    }

    pub fn toggle_selected_ignored(&mut self, cx: &mut Context<Self>) {
        let Some(reference) = self.selected_pull().map(|p| p.reference.clone()) else {
            cx.emit(InboxEvent::Notify("Select a pull request first".into()));
            return;
        };
        let Some(entry) = self
            .sections
            .iter_mut()
            .flat_map(|section| section.pulls.iter_mut())
            .find(|entry| entry.pull.reference == reference)
        else {
            return;
        };
        let ignored = !entry.ignored;
        if let Err(error) = self.store.set_ignored(&reference, ignored) {
            cx.emit(InboxEvent::Notify(format!("Couldn't save: {error}")));
            return;
        }
        entry.ignored = ignored;
        cx.emit(InboxEvent::Notify(if ignored {
            format!("Ignoring {reference}; it will stay out of your inbox until you unignore it")
        } else {
            format!("{reference} is back in your inbox")
        }));
        self.rebuild_rows(cx);
        cx.notify();
    }

    pub fn toggle_show_ignored(&mut self, cx: &mut Context<Self>) {
        self.show_ignored = !self.show_ignored;
        let ignored = self
            .sections
            .iter()
            .flat_map(|section| section.pulls.iter())
            .filter(|entry| entry.ignored)
            .count();
        cx.emit(InboxEvent::Notify(if self.show_ignored {
            format!("Showing {ignored} ignored pull request{}", plural(ignored))
        } else {
            "Hiding ignored pull requests".into()
        }));
        self.rebuild_rows(cx);
        cx.notify();
    }

    fn position_of(&self, reference: &PullRef) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| row.reference() == Some(reference))
    }

    fn first_pull_row(&self) -> Option<usize> {
        self.rows.iter().position(|row| row.reference().is_some())
    }

    fn selected_reference(&self) -> Option<&PullRef> {
        self.rows.get(self.selected?)?.reference()
    }

    fn selected_pull(&self) -> Option<&crate::model::PullSummary> {
        match self.rows.get(self.selected?) {
            Some(Row::Pull(entry)) => Some(&entry.pull),
            _ => None,
        }
    }

    pub fn unread_count(&self) -> usize {
        self.listed()
            .filter(|entry| entry.unread && !entry.ignored)
            .count()
    }

    pub fn move_selection(&mut self, direction: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let mut ix = self.selected.unwrap_or(0);
        loop {
            let next = ix.saturating_add_signed(direction);
            if next == ix || next >= self.rows.len() {
                break;
            }
            ix = next;
            if self.rows[ix].reference().is_some() {
                self.selected = Some(ix);
                self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
                cx.notify();
                break;
            }
        }
    }

    pub fn open_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(reference) = self.selected_reference() {
            cx.emit(InboxEvent::Open(reference.clone()));
        }
    }

    /// Shows `reference` as read, now that it has been opened. The review
    /// records the visit itself. Returns whether it was unread.
    pub fn mark_read(&mut self, reference: &PullRef, cx: &mut Context<Self>) -> bool {
        let mut was_unread = false;
        for entry in self
            .sections
            .iter_mut()
            .flat_map(|section| section.pulls.iter_mut())
        {
            if entry.pull.reference == *reference && entry.unread {
                entry.unread = false;
                was_unread = true;
            }
        }
        if was_unread {
            self.rebuild_rows(cx);
            cx.notify();
        }
        was_unread
    }

    pub fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        let show_ignored = self.show_ignored;
        for entry in self
            .sections
            .iter_mut()
            .flat_map(|section| section.pulls.iter_mut())
            .filter(|entry| entry.unread && (show_ignored || !entry.ignored))
        {
            if let Err(error) = self.store.mark_visited(&entry.pull.reference) {
                log::warn!("marking {} read failed: {error:#}", entry.pull.reference);
                continue;
            }
            entry.unread = false;
        }
        self.rebuild_rows(cx);
        cx.notify();
    }

    pub fn entries(&self) -> Vec<InboxEntry> {
        self.listed().cloned().collect()
    }

    fn render_row(
        &self,
        ix: usize,
        row: &Row,
        focused: bool,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            Row::Header(title, count) => h_flex()
                .h_12()
                .items_end()
                .pb_1p5()
                .px_4()
                .gap_2()
                .text_xs()
                .font_medium()
                .text_color(cx.theme().muted_foreground)
                .child(title.clone())
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground.opacity(0.6))
                        .child(format!("{count}")),
                )
                .into_any_element(),
            Row::Pull(entry) => {
                let pull = &entry.pull;
                let reference = pull.reference.clone();
                let is_current = self.current.as_ref() == Some(&reference);
                let is_selected = self.selected == Some(ix);
                let icon = match (pull.state, pull.draft) {
                    (PullState::Merged, _) => Icon::new(gpui_kit::assets::IconName::GitMerge),
                    (PullState::Closed, _) => {
                        Icon::new(gpui_kit::assets::IconName::GitPullRequestClosed)
                    }
                    (_, true) => Icon::new(gpui_kit::assets::IconName::GitPullRequestDraft),
                    _ => Icon::new(gpui_kit::assets::IconName::GitPullRequest),
                };
                let muted = cx.theme().muted_foreground;
                let accent = cx.theme().primary;
                h_flex()
                    .id(SharedString::from(reference.to_string()))
                    .h_12()
                    .w_full()
                    .px_4()
                    .gap_3()
                    .min_w_0()
                    .cursor_pointer()
                    .when(is_selected || is_current, |this| {
                        this.bg(cx.theme().list_active)
                    })
                    .when(focused && is_selected, |this| {
                        this.border_l_2()
                            .border_color(cx.theme().list_active_border)
                    })
                    .hover(|this| this.bg(cx.theme().list_hover))
                    .child(super::comments::avatar(
                        &pull.author,
                        pull.author_avatar.as_deref(),
                        cx,
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .min_w_0()
                                    .truncate()
                                    .when(entry.unread && !entry.ignored, |this| this.font_medium())
                                    .when(!entry.unread || entry.ignored, |this| {
                                        this.text_color(cx.theme().foreground.opacity(0.8))
                                    })
                                    .when(entry.ignored, |this| this.text_color(muted))
                                    .child(pull.title.clone()),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .text_xs()
                                    .text_color(muted)
                                    .min_w_0()
                                    .child(div().truncate().min_w_0().child(if compact {
                                        format!("{}#{}", pull.reference.repo, pull.reference.number)
                                    } else {
                                        format!(
                                            "{}/{}#{}",
                                            pull.reference.owner,
                                            pull.reference.repo,
                                            pull.reference.number
                                        )
                                    }))
                                    .child(
                                        div().flex_none().text_color(muted.opacity(0.5)).child("·"),
                                    )
                                    .child(div().flex_none().child(pull.author.clone()))
                                    .when(pull.draft || pull.state != PullState::Open, |this| {
                                        this.child(
                                            div()
                                                .flex_none()
                                                .child(icon.xsmall().text_color(muted)),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_none()
                            .items_end()
                            .gap_0p5()
                            .text_xs()
                            .text_color(muted)
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .when(entry.ignored, |this| {
                                        this.child(
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(cx.theme().muted)
                                                .text_color(muted)
                                                .child("ignored"),
                                        )
                                    })
                                    .child(relative(pull.updated_at))
                                    .when(entry.unread && !entry.ignored, |this| {
                                        this.child(div().size_1p5().rounded_full().bg(accent))
                                    }),
                            )
                            .when(pull.comment_count > 0, |this| {
                                this.child(
                                    h_flex()
                                        .gap_0p5()
                                        .text_color(muted.opacity(0.7))
                                        .child(
                                            Icon::new(gpui_kit::assets::IconName::MessageSquare)
                                                .xsmall(),
                                        )
                                        .child(format!("{}", pull.comment_count)),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(ix);
                        cx.emit(InboxEvent::Open(reference.clone()));
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Row::Goto(reference) => {
                let reference = reference.clone();
                let is_selected = self.selected == Some(ix);
                h_flex()
                    .id(SharedString::from(format!("goto-{reference}")))
                    .h_12()
                    .w_full()
                    .px_4()
                    .gap_3()
                    .min_w_0()
                    .cursor_pointer()
                    .when(is_selected, |this| this.bg(cx.theme().list_active))
                    .when(focused && is_selected, |this| {
                        this.border_l_2()
                            .border_color(cx.theme().list_active_border)
                    })
                    .hover(|this| this.bg(cx.theme().list_hover))
                    .child(
                        Icon::new(gpui_kit::assets::IconName::GitPullRequest)
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(format!("Open {reference}")),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(ix);
                        cx.emit(InboxEvent::Open(reference.clone()));
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }

    pub fn render_list(
        &self,
        compact: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = self.rows.clone();
        let focused = self.has_focus(window, cx) && window.last_input_was_keyboard();
        let filtering = !self.filter.read(cx).value().trim().is_empty();
        let entity = cx.entity().downgrade();
        let body = if self.loading && rows.is_empty() {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_4()
                .child(super::loading::large("inbox-loading", cx))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Loading pull requests…"),
                )
                .into_any_element()
        } else if let Some(error) = &self.error
            && rows.is_empty()
        {
            v_flex()
                .size_full()
                .p_6()
                .gap_3()
                .child(div().font_medium().child("Couldn't load pull requests"))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(error.clone()),
                )
                .child(
                    Button::new("retry")
                        .label("Retry")
                        .w_auto()
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
                .into_any_element()
        } else if rows.is_empty() {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    Icon::new(if filtering {
                        IconName::Search
                    } else {
                        IconName::Inbox
                    })
                    .size_8()
                    .text_color(cx.theme().muted_foreground),
                )
                .child(if filtering {
                    "No pull requests match"
                } else {
                    "Nothing waiting on you"
                })
                .into_any_element()
        } else {
            div()
                .id("inbox-list")
                .relative()
                .size_full()
                .child(
                    uniform_list("inbox-rows", rows.len(), move |range, _, cx| {
                        let Some(entity) = entity.upgrade() else {
                            return Vec::new();
                        };
                        entity.update(cx, |this, cx| {
                            range
                                .map(|ix| this.render_row(ix, &rows[ix], focused, compact, cx))
                                .collect()
                        })
                    })
                    .size_full()
                    .track_scroll(&self.scroll),
                )
                .child(Scrollbar::vertical(&self.scroll))
                .into_any_element()
        };
        // The field sits outside the list's key context, so that the list's
        // single-letter keys are typed into it. The arrows still move the
        // selection, and enter opens it.
        let filter = div()
            .flex_none()
            .map(|this| {
                if compact {
                    this.px_3().pb_2()
                } else {
                    this.px_4().py_2()
                }
            })
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.move_selection(-1, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.move_selection(1, cx);
            }))
            .child(
                Input::new(&self.filter)
                    .id("inbox-filter")
                    .when(compact, |this| this.small())
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).small()),
            );
        v_flex()
            .size_full()
            .min_h_0()
            .child(filter)
            .child(
                div()
                    .id("inbox")
                    .flex_1()
                    .min_h_0()
                    .track_focus(&self.focus_handle)
                    .key_context("OgreList")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.focus_handle.focus(window, cx)),
                    )
                    .child(body),
            )
            .into_any_element()
    }
}

impl Render for InboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_list(false, window, cx)
    }
}
