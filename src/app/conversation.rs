use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    diff::DiffLinePosition,
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use jiff::Timestamp;

use super::comments::avatar;
use super::reactions::{reaction_picker, reaction_pills};
use super::review::{Review, diff_side};
use crate::format::{plural, preview, preview_all, relative, short_sha, split_path};
use crate::model::{Comment, Commit, ForcePush, Note, Review as PullReview, ReviewState, Thread};
use crate::session::Revision;
use crate::session::{self, TimelineItem};

/// A row of the conversation that the arrow keys stop on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKey {
    Note(i64),
    /// The heading over a run of notes or comments.
    Group(String),
    Thread(usize),
    /// An event in the activity, counted from the newest.
    Activity(usize),
}

enum Event {
    Push {
        author: String,
        commits: Vec<Commit>,
        at: Timestamp,
    },
    ForcePush(ForcePush),
    Review(PullReview),
    Comment(Comment),
    ThreadComment {
        thread_ix: usize,
        thread: Thread,
        comment: Comment,
        reply: bool,
    },
}

impl Event {
    fn at(&self) -> Timestamp {
        match self {
            Event::Push { at, .. } => *at,
            Event::ForcePush(f) => f.at,
            Event::Review(r) => r.submitted_at.unwrap_or(Timestamp::UNIX_EPOCH),
            Event::Comment(c) => c.created_at,
            Event::ThreadComment { comment, .. } => comment.created_at,
        }
    }

    /// The part of the pull request this event brought, to show as a diff.
    fn revision(&self) -> Option<Revision> {
        match self {
            Event::Push {
                author, commits, ..
            } => Some(Revision::Push {
                from: commits.first()?.parent.clone()?,
                to: commits.last()?.sha.clone(),
                author: author.clone(),
                count: commits.len(),
            }),
            Event::ForcePush(f) => Some(Revision::ForcePush(f.clone())),
            _ => None,
        }
    }

    fn actor(&self) -> &str {
        match self {
            Event::Push { author, .. } => author,
            Event::ForcePush(f) => &f.actor,
            Event::Review(r) => &r.author,
            Event::Comment(c) => &c.author,
            Event::ThreadComment { comment, .. } => &comment.author,
        }
    }
}

fn group_events(review: &Review, items: Vec<TimelineItem>) -> Vec<Event> {
    let mut events: Vec<Event> = Vec::new();
    for item in items {
        match item {
            TimelineItem::Commit(commit) => {
                if let Some(Event::Push {
                    author,
                    commits,
                    at,
                }) = events.last_mut()
                    && *author == commit.author
                    && commit.date.duration_since(*at).as_secs() < 3600 * 6
                {
                    *at = commit.date;
                    commits.push(commit);
                } else {
                    events.push(Event::Push {
                        author: commit.author.clone(),
                        at: commit.date,
                        commits: vec![commit],
                    });
                }
            }
            TimelineItem::ForcePush(f) => events.push(Event::ForcePush(f)),
            TimelineItem::Review(r) => events.push(Event::Review(r)),
            TimelineItem::Comment(c) => events.push(Event::Comment(c)),
            TimelineItem::ThreadComment { thread, comment } => {
                let thread_ix = review
                    .threads
                    .iter()
                    .position(|t| t.node_id == thread.node_id)
                    .unwrap_or(0);
                let reply = thread.comments.first().map(|c| c.id) != Some(comment.id);
                events.push(Event::ThreadComment {
                    thread_ix,
                    thread,
                    comment,
                    reply,
                });
            }
        }
    }
    events.reverse();
    events
}

fn thread_target(thread: &Thread) -> Option<DiffLinePosition> {
    thread.line.map(|line| {
        DiffLinePosition::new(thread.path.clone(), diff_side(thread.side), line as usize)
    })
}

impl Review {
    fn toggle_activity(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.expanded_activity.remove(&id) {
            self.expanded_activity.insert(id);
        }
        cx.notify();
    }

    /// Moves the arrow keys' row up or down, and takes the diff along to a
    /// thread or a note's lines.
    pub fn move_conversation(
        &mut self,
        direction: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conversation_rows.is_empty() {
            return;
        }
        let current = self.conversation_cursor.as_ref().and_then(|cursor| {
            self.conversation_rows
                .iter()
                .position(|(key, _)| key == cursor)
        });
        let ix = match current {
            Some(ix) => ix
                .saturating_add_signed(direction)
                .min(self.conversation_rows.len() - 1),
            None => 0,
        };
        let (key, element) = self.conversation_rows[ix].clone();
        self.conversation_scroll.scroll_to_item(element);
        self.conversation_cursor = Some(key.clone());
        match key {
            RowKey::Note(id) => self.jump_to_note(id, window, cx),
            RowKey::Thread(thread_ix) => self.jump_to_thread(thread_ix, cx),
            RowKey::Activity(ix) => {
                if let Some(Event::ThreadComment { thread_ix, .. }) = self.events().get(ix) {
                    self.jump_to_thread(*thread_ix, cx);
                }
            }
            RowKey::Group(_) => {}
        }
        cx.notify();
    }

    /// Does what a click on the arrow keys' row would.
    pub fn confirm_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.conversation_cursor.clone() {
            Some(RowKey::Note(id)) => {
                if self.notes.iter().any(|n| n.id == id && n.at.is_some()) {
                    self.jump_to_note(id, window, cx);
                    self.focus_diff(window, cx);
                } else {
                    self.toggle_note(id, cx);
                }
            }
            Some(RowKey::Group(key)) => self.toggle_group(&key, cx),
            Some(RowKey::Thread(thread_ix)) => {
                self.jump_to_thread(thread_ix, cx);
                self.focus_diff(window, cx);
            }
            Some(RowKey::Activity(ix)) => match self.events().get(ix) {
                Some(Event::ThreadComment { thread_ix, .. }) => {
                    self.jump_to_thread(*thread_ix, cx);
                    self.focus_diff(window, cx);
                }
                Some(Event::Review(r)) if !r.body.trim().is_empty() => {
                    self.toggle_activity(r.id, cx)
                }
                Some(Event::Comment(c)) => self.toggle_activity(c.id, cx),
                Some(event) => {
                    if let Some(revision) = event.revision() {
                        self.show_revision(revision, window, cx);
                    }
                }
                None => {}
            },
            None => {}
        }
    }

    fn events(&self) -> Vec<Event> {
        match &self.loaded {
            Some(loaded) => group_events(self, session::timeline(&loaded.pull)),
            None => Vec::new(),
        }
    }

    /// A row of the conversation, marked when the arrow keys are on it.
    fn row(
        &self,
        key: RowKey,
        id: SharedString,
        active: bool,
        fresh: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let on = self.conversation_cursor.as_ref() == Some(&key);
        let focused =
            self.conversation_focus.is_focused(window) && window.last_input_was_keyboard();
        row(id, active || on, fresh, cx)
            .relative()
            .when(on && focused, |this| this.child(cursor_bar(cx)))
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.conversation_cursor = Some(key.clone());
                    cx.notify();
                }),
            )
    }

    fn toggle_note(&mut self, id: i64, cx: &mut Context<Self>) {
        if !self.expanded_notes.remove(&id) {
            self.expanded_notes.insert(id);
        }
        cx.notify();
    }

    fn toggle_group(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.expanded_groups.remove(key) {
            self.expanded_groups.insert(key.to_string());
        }
        cx.notify();
    }

    /// The row that stands for a run of notes or comments left together,
    /// and opens to show each of them.
    fn render_group_header(
        &self,
        key: String,
        group: GroupHeader,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let expanded = self.expanded_groups.contains(&key);
        self.row(
            RowKey::Group(key.clone()),
            SharedString::from(format!("group-{key}")),
            false,
            group.fresh,
            window,
            cx,
        )
        .children(group.icon)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .min_w_0()
                        .child(group.who)
                        .child(div().text_color(muted).child(group.what))
                        .child(div().flex_1())
                        .child(div().flex_none().text_color(muted).child(group.when)),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(muted)
                        .truncate()
                        .child(group.files),
                ),
        )
        .child(
            div().flex_none().mt_1().child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall()
                .text_color(muted.opacity(0.6)),
            ),
        )
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(&key, cx)))
        .into_any_element()
    }

    pub(super) fn jump_to_thread(&mut self, thread_ix: usize, cx: &mut Context<Self>) {
        let Some(thread) = self.threads.get(thread_ix).cloned() else {
            return;
        };
        if self.shown.is_some() {
            self.show_full_diff(cx);
        }
        match thread_target(&thread) {
            Some(position) => self.reveal_thread(thread_ix, position, cx),
            None => {
                self.thread_cursor = Some(thread_ix);
                self.selected_file = Some(thread.path.clone().into());
                self.diff.update(cx, |state, cx| {
                    state.set_file_collapsed(&thread.path, false, cx);
                    state.scroll_to_file(&thread.path, cx);
                });
                cx.notify();
            }
        }
    }

    /// Shows the lines a private note is about, going to the diff it was
    /// written on if that isn't the one on screen.
    fn jump_to_note(&mut self, note_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self
            .notes
            .iter()
            .find(|n| n.id == note_id)
            .and_then(|n| n.at.clone())
        else {
            return;
        };
        let position = DiffLinePosition::new(at.path.clone(), diff_side(at.side), at.line as usize);
        let on_screen = |this: &Self| this.shown_commits().is_some_and(|s| s.has_note(&at));
        if !on_screen(self) {
            let Some(on) = &at.on else {
                self.show_full_diff_at(Some(position.clone()), cx);
                self.selected_file = Some(position.path().clone());
                cx.notify();
                return;
            };
            let commit = self.loaded.as_ref().and_then(|loaded| {
                let commits = loaded.pull.commits.iter().enumerate();
                commits
                    .filter(|(_, c)| c.sha == on.to && c.parent.as_ref() == Some(&on.from))
                    .map(|(index, commit)| Revision::Commit {
                        index,
                        commit: commit.clone(),
                    })
                    .next()
            });
            let Some(commit) = commit else {
                cx.emit(super::review::ReviewEvent::Notify(format!(
                    "That note is on commit {}, which is no longer in the pull request",
                    short_sha(&on.to)
                )));
                return;
            };
            self.show_revision(commit, window, cx);
            // The commit's diff may still be on its way, with nothing to
            // scroll to yet.
            if !on_screen(self) || self.diff.read(cx).files().is_empty() {
                return;
            }
        }
        self.selected_file = Some(position.path().clone());
        self.diff.update(cx, |state, cx| {
            state.set_file_collapsed(position.path(), false, cx);
            state.scroll_to_line(position, cx);
        });
        cx.notify();
    }

    fn render_note_row(&self, note: &Note, window: &Window, cx: &Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note_id = note.id;
        // A note on lines is in full in the diff. One on the pull request
        // has nowhere else to be read, so it opens here.
        let location = match &note.at {
            Some(at) => {
                let (_, name) = split_path(&at.path);
                match &at.on {
                    Some(on) => format!("{name}:{} in {}", at.line, short_sha(on.commit(at.side))),
                    None => format!("{name}:{}", at.line),
                }
            }
            None => "pull request".to_string(),
        };
        let on_lines = note.at.is_some();
        let expanded = !on_lines && self.expanded_notes.contains(&note_id);
        let body = if expanded {
            body_preview(format!("private-note-body-{note_id}"), &note.body, true, cx)
        } else {
            let text = if on_lines {
                preview(&note.body, 160)
            } else {
                preview_all(&note.body, 160)
            };
            div()
                .text_sm()
                .text_color(cx.theme().foreground.opacity(0.85))
                .child(text)
                .into_any_element()
        };
        self.row(
            RowKey::Note(note_id),
            SharedString::from(format!("private-note-{note_id}")),
            false,
            false,
            window,
            cx,
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        // Quieter than a thread: no avatar, and a name only
                        // for a note that isn't the reviewer's own.
                        .children(super::comments::priority_dot(note.priority, cx))
                        .when(note.by_agent, |this| this.child("agent"))
                        .child(
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .truncate()
                                .min_w_0()
                                .child(location),
                        )
                        .child(div().flex_1())
                        .child(div().child(relative(note.created_at))),
                )
                .child(body),
        )
        .child(if on_lines {
            jump_icon(cx)
        } else {
            Button::new(SharedString::from(format!("delete-private-note-{note_id}")))
                .ghost()
                .xsmall()
                .icon(gpui_kit::assets::IconName::Trash)
                .tooltip("Delete note")
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.delete_note(note_id, window, cx)
                }))
                .into_any_element()
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            if on_lines {
                this.jump_to_note(note_id, window, cx)
            } else {
                this.toggle_note(note_id, cx)
            }
        }))
        .into_any_element()
    }

    pub fn render_conversation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(loaded) = self.loaded.clone() else {
            return div().into_any_element();
        };
        let since = loaded.visit.previous_opened_at;
        let viewer = loaded.pull.viewer.clone();
        let muted = cx.theme().muted_foreground;
        let is_new = |at: Timestamp, actor: &str| since.is_some_and(|s| at > s) && actor != viewer;

        let mut open: Vec<(usize, &Thread)> = self
            .threads
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.resolved)
            .collect();
        let file_order: std::collections::HashMap<&str, usize> = self
            .files()
            .iter()
            .enumerate()
            .map(|(ix, f)| (f.path.as_str(), ix))
            .collect();
        open.retain(|(_, t)| !t.comments.is_empty());
        open.sort_by_key(|(_, t)| {
            (
                t.outdated,
                file_order
                    .get(t.path.as_str())
                    .copied()
                    .unwrap_or(usize::MAX),
                t.line.unwrap_or(0),
            )
        });
        let open_threads = open.len();

        let mut thread_rows: Vec<(Option<RowKey>, AnyElement)> = Vec::new();
        for (ix, thread) in open {
            let Some(first) = thread.comments.first() else {
                continue;
            };
            let last = thread.comments.last().unwrap_or(first);
            let replies = thread.comments.len() - 1;
            let (_, name) = split_path(&thread.path);
            let location = match thread.line {
                Some(line) => format!("{name}:{line}"),
                None => format!("{name} · outdated"),
            };
            let fresh = thread
                .comments
                .iter()
                .any(|c| is_new(c.created_at, &c.author));
            thread_rows.push((
                Some(RowKey::Thread(ix)),
                self.row(
                    RowKey::Thread(ix),
                    SharedString::from(format!("open-thread-{}", thread.node_id)),
                    self.thread_cursor == Some(ix),
                    fresh,
                    window,
                    cx,
                )
                .child(avatar(&first.author, first.author_avatar.as_deref(), cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_2()
                                .text_xs()
                                .child(
                                    div()
                                        .font_medium()
                                        .text_sm()
                                        .text_color(cx.theme().foreground)
                                        .child(first.author.clone()),
                                )
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(muted)
                                        .truncate()
                                        .min_w_0()
                                        .child(location),
                                )
                                .child(div().flex_1())
                                .child(div().text_color(muted).child(relative(last.created_at))),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().foreground.opacity(0.85))
                                .child(preview(&first.body, 110)),
                        )
                        .when(replies > 0, |this| {
                            this.child(div().text_xs().text_color(muted).child(format!(
                                "{replies} repl{} · last from {}",
                                if replies == 1 { "y" } else { "ies" },
                                last.author
                            )))
                        }),
                )
                .child(jump_icon(cx))
                .on_click(cx.listener(move |this, _, _, cx| this.jump_to_thread(ix, cx)))
                .into_any_element(),
            ));
        }

        let events = group_events(self, session::timeline(&loaded.pull));
        let mut activity_rows: Vec<(Option<RowKey>, AnyElement)> = Vec::new();
        let mut divider_done = since.is_none();
        let fresh_at = |ix: usize| is_new(events[ix].at(), events[ix].actor());
        // Comments one person left on the diff in one go are one row, which
        // opens to show each.
        let together = |a: usize, b: usize| {
            matches!(
                (&events[a], &events[b]),
                (Event::ThreadComment { .. }, Event::ThreadComment { .. })
            ) && events[a].actor() == events[b].actor()
                && fresh_at(a) == fresh_at(b)
                && left_together(events[a].at(), events[b].at())
        };
        let mut ix = 0;
        while ix < events.len() {
            let fresh = fresh_at(ix);
            if !divider_done && !fresh {
                if ix > 0 {
                    activity_rows.push((None, last_visit_divider(cx)));
                }
                divider_done = true;
            }
            let mut end = ix + 1;
            while end < events.len() && together(end - 1, end) {
                end += 1;
            }
            let mut indent = false;
            if end - ix > 1 {
                let run = &events[ix..end];
                let files = run.iter().filter_map(|event| match event {
                    Event::ThreadComment { thread, .. } => Some(thread.path.as_str()),
                    _ => None,
                });
                let key = format!("comments:{ix}:{}", run.len());
                let header = GroupHeader {
                    icon: Some(event_icon(
                        Icon::new(gpui_kit::assets::IconName::MessageSquareText),
                        muted,
                        cx,
                    )),
                    who: div()
                        .font_medium()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child(events[ix].actor().to_string())
                        .into_any_element(),
                    what: format!("left {} comments", run.len()),
                    files: file_names(files),
                    when: relative(events[ix].at()),
                    fresh,
                };
                activity_rows.push((
                    Some(RowKey::Group(key.clone())),
                    self.render_group_header(key.clone(), header, window, cx),
                ));
                if !self.expanded_groups.contains(&key) {
                    ix = end;
                    continue;
                }
                indent = true;
            }
            for (ix, event) in events.iter().enumerate().take(end).skip(ix) {
                let element = self.render_event(ix, event, fresh, window, cx);
                activity_rows.push((
                    Some(RowKey::Activity(ix)),
                    if indent {
                        indented(element, cx)
                    } else {
                        element
                    },
                ));
            }
            ix = end;
        }

        let mut rows: Vec<(Option<RowKey>, AnyElement)> = Vec::new();
        if !self.notes.is_empty() {
            rows.push(plain(section_header(
                "Private notes",
                format!("{} · only on this machine", self.notes.len()),
                cx,
            )));
            // Notes left in one go are one row, which opens to show each.
            let runs = self.notes.chunk_by(|a, b| {
                a.by_agent == b.by_agent && left_together(a.created_at, b.created_at)
            });
            for run in runs {
                let mut indent = false;
                if run.len() > 1 {
                    let key = format!("notes:{}", run[0].id);
                    let files = run
                        .iter()
                        .filter_map(|n| Some(n.at.as_ref()?.path.as_str()));
                    let header = GroupHeader {
                        icon: None,
                        who: div()
                            .text_color(muted)
                            .child(run[0].author())
                            .into_any_element(),
                        what: format!("{} notes", run.len()),
                        files: file_names(files),
                        when: relative(run[run.len() - 1].created_at),
                        fresh: false,
                    };
                    rows.push((
                        Some(RowKey::Group(key.clone())),
                        self.render_group_header(key.clone(), header, window, cx),
                    ));
                    if !self.expanded_groups.contains(&key) {
                        continue;
                    }
                    indent = true;
                }
                for note in run {
                    let element = self.render_note_row(note, window, cx);
                    rows.push((
                        Some(RowKey::Note(note.id)),
                        if indent {
                            indented(element, cx)
                        } else {
                            element
                        },
                    ));
                }
            }
        }
        rows.push(plain(section_header(
            "Open threads",
            format!("{open_threads}"),
            cx,
        )));
        if open_threads == 0 {
            rows.push(plain(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child("Nothing unresolved")
                    .into_any_element(),
            ));
        }
        rows.extend(thread_rows);
        let activity_start = rows.len();
        rows.push(plain(section_header("Activity", String::new(), cx)));
        rows.extend(activity_rows);
        let (keys, rows): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        self.conversation_rows = keys
            .into_iter()
            .enumerate()
            .filter_map(|(element, key)| Some((key?, element)))
            .collect();
        if self.conversation_jump.take().is_some() {
            self.conversation_scroll
                .scroll_to_top_of_item(activity_start);
        }

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .id("conversation-scroll")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pb_4()
                    .overflow_y_scroll()
                    .track_scroll(&self.conversation_scroll)
                    .track_focus(&self.conversation_focus)
                    .key_context("OgreList")
                    .on_mouse_down(
                        gpui_kit::MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.conversation_focus.focus(window, cx)
                        }),
                    )
                    .children(rows)
                    .vertical_scrollbar(&self.conversation_scroll),
            )
            .into_any_element()
    }

    fn render_event(
        &self,
        ix: usize,
        event: &Event,
        fresh: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let id = SharedString::from(format!("activity-{ix}"));
        let key = RowKey::Activity(ix);
        let when = relative(event.at());
        match event {
            Event::Push {
                author, commits, ..
            } => {
                let shown: Vec<AnyElement> = commits
                    .iter()
                    .rev()
                    .take(4)
                    .map(|c| {
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .text_xs()
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(muted)
                                    .child(short_sha(&c.sha).to_string()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(cx.theme().foreground.opacity(0.85))
                                    .child(c.headline.clone()),
                            )
                            .into_any_element()
                    })
                    .collect();
                let more = commits.len().saturating_sub(4);
                self.row(key, id, false, fresh, window, cx)
                    .when_some(event.revision(), |this, revision| {
                        this.on_click(cx.listener(move |this, _, window, cx| {
                            this.show_revision(revision.clone(), window, cx)
                        }))
                    })
                    .child(event_icon(
                        Icon::new(gpui_kit::assets::IconName::GitCommitHorizontal),
                        muted,
                        cx,
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(event_title(
                                author,
                                &format!(
                                    "pushed {} commit{}",
                                    commits.len(),
                                    plural(commits.len())
                                ),
                                &when,
                                cx,
                            ))
                            .children(shown)
                            .when(more > 0, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(format!("and {more} more")),
                                )
                            }),
                    )
                    .child(diff_icon(cx))
                    .into_any_element()
            }
            Event::ForcePush(f) => self
                .row(key, id, false, fresh, window, cx)
                .on_click({
                    let revision = Revision::ForcePush(f.clone());
                    cx.listener(move |this, _, window, cx| {
                        this.show_revision(revision.clone(), window, cx)
                    })
                })
                .child(event_icon(
                    Icon::new(gpui_kit::assets::IconName::Zap),
                    cx.theme().warning,
                    cx,
                ))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(event_title(&f.actor, "force-pushed the branch", &when, cx))
                        .child(
                            div()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(muted)
                                .child(format!(
                                    "{} → {}",
                                    short_sha(&f.before),
                                    short_sha(&f.after)
                                )),
                        ),
                )
                .child(diff_icon(cx))
                .into_any_element(),
            Event::Review(r) => {
                let (icon, color, verb) = match r.state {
                    ReviewState::Approved => (
                        Icon::new(IconName::CircleCheck),
                        cx.theme().success,
                        "approved",
                    ),
                    ReviewState::ChangesRequested => (
                        Icon::new(IconName::CircleX),
                        cx.theme().danger,
                        "requested changes",
                    ),
                    ReviewState::Dismissed => (
                        Icon::new(IconName::Ban),
                        muted,
                        "had their review dismissed",
                    ),
                    _ => (
                        Icon::new(gpui_kit::assets::IconName::MessageSquareText),
                        muted,
                        "reviewed",
                    ),
                };
                let has_body = !r.body.trim().is_empty();
                let expanded = self.expanded_activity.contains(&r.id);
                let review_id = r.id;
                self.row(key, id, false, fresh, window, cx)
                    .child(event_icon(icon, color, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(event_title(&r.author, verb, &when, cx))
                            .when(has_body, |this| {
                                this.child(body_preview(
                                    format!("review-body-{review_id}"),
                                    &r.body,
                                    expanded,
                                    cx,
                                ))
                            }),
                    )
                    .when(has_body, |this| {
                        this.on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_activity(review_id, cx)),
                        )
                    })
                    .into_any_element()
            }
            Event::Comment(c) => {
                let comment_id = c.id;
                let expanded = self.expanded_activity.contains(&comment_id);
                let review = cx.entity().downgrade();
                self.row(key, id, false, fresh, window, cx)
                    .child(event_icon(
                        Icon::new(gpui_kit::assets::IconName::MessageSquare),
                        muted,
                        cx,
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(event_title(&c.author, "commented", &when, cx))
                            .child(body_preview(
                                format!("comment-body-{comment_id}"),
                                &c.body,
                                expanded,
                                cx,
                            ))
                            .children(reaction_pills(&review, c, cx)),
                    )
                    .child(reaction_picker(&review, c, cx))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.toggle_activity(comment_id, cx)),
                    )
                    .into_any_element()
            }
            Event::ThreadComment {
                thread_ix,
                thread,
                comment,
                reply,
            } => {
                let thread_ix = *thread_ix;
                let (_, name) = split_path(&thread.path);
                let location = match thread.line {
                    Some(line) => format!("{name}:{line}"),
                    None => format!("{name} (outdated)"),
                };
                let verb = if *reply { "replied on" } else { "commented on" };
                self.row(
                    key,
                    id,
                    self.thread_cursor == Some(thread_ix),
                    fresh,
                    window,
                    cx,
                )
                .child(event_icon(
                    Icon::new(if *reply {
                        gpui_kit::assets::IconName::Reply
                    } else {
                        gpui_kit::assets::IconName::MessageSquarePlus
                    }),
                    if thread.resolved {
                        muted
                    } else {
                        cx.theme().info
                    },
                    cx,
                ))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .text_xs()
                                .min_w_0()
                                .child(
                                    div()
                                        .font_medium()
                                        .text_sm()
                                        .text_color(cx.theme().foreground)
                                        .child(comment.author.clone()),
                                )
                                .child(div().text_color(muted).child(verb))
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(muted)
                                        .truncate()
                                        .min_w_0()
                                        .child(location),
                                )
                                .child(div().flex_1())
                                .child(div().flex_none().text_color(muted).child(when)),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().foreground.opacity(0.85))
                                .child(preview(&comment.body, 140)),
                        ),
                )
                .child(jump_icon(cx))
                .on_click(cx.listener(move |this, _, _, cx| this.jump_to_thread(thread_ix, cx)))
                .into_any_element()
            }
        }
    }
}

/// The mark down the left of the row the arrow keys are on.
fn cursor_bar(cx: &App) -> gpui_kit::Div {
    div()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w_0p5()
        .bg(cx.theme().list_active_border)
}

/// What the row for a run of notes or comments says.
struct GroupHeader {
    icon: Option<AnyElement>,
    who: AnyElement,
    what: String,
    /// The files they are on.
    files: String,
    when: String,
    fresh: bool,
}

/// Whether two things were written in one sitting.
fn left_together(a: Timestamp, b: Timestamp) -> bool {
    a.duration_since(b).as_secs().abs() < 30 * 60
}

/// The names of the files at `paths`, each once.
fn file_names<'a>(paths: impl Iterator<Item = &'a str>) -> String {
    let mut names: Vec<&str> = Vec::new();
    for path in paths {
        let (_, name) = split_path(path);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(", ")
}

/// A row set in under the heading of its run.
fn indented(row: AnyElement, cx: &App) -> AnyElement {
    div()
        .w_full()
        .pl_3()
        .border_l_2()
        .border_color(cx.theme().sidebar_border)
        .child(row)
        .into_any_element()
}

/// A row the arrow keys pass over.
fn plain(element: AnyElement) -> (Option<RowKey>, AnyElement) {
    (None, element)
}

fn row(id: SharedString, active: bool, fresh: bool, cx: &App) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .w_full()
        .px_3()
        .py_2()
        .gap_2p5()
        .items_start()
        .border_b_1()
        .border_color(cx.theme().sidebar_border)
        .when(active, |this| this.bg(cx.theme().list_active))
        .when(fresh, |this| {
            this.border_l_2().border_color(cx.theme().primary)
        })
        .hover(|this| this.bg(cx.theme().list_hover))
        .cursor_pointer()
}

fn event_icon(icon: Icon, color: Hsla, _cx: &App) -> AnyElement {
    div()
        .flex_none()
        .size_5()
        .mt_0p5()
        .flex()
        .items_center()
        .justify_center()
        .child(icon.small().text_color(color))
        .into_any_element()
}

fn body_preview(id: String, body: &str, expanded: bool, cx: &App) -> AnyElement {
    if expanded {
        div()
            .text_sm()
            .child(
                gpui_kit::component::text::TextView::markdown(
                    SharedString::from(id),
                    body.to_string(),
                )
                .selectable(true),
            )
            .into_any_element()
    } else {
        div()
            .text_sm()
            .text_color(cx.theme().foreground.opacity(0.85))
            .child(preview(body, 160))
            .into_any_element()
    }
}

fn event_title(actor: &str, verb: &str, when: &str, cx: &App) -> AnyElement {
    h_flex()
        .gap_1p5()
        .text_xs()
        .min_w_0()
        .child(
            div()
                .font_medium()
                .text_sm()
                .text_color(cx.theme().foreground)
                .child(actor.to_string()),
        )
        .child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child(verb.to_string()),
        )
        .child(div().flex_1())
        .child(
            div()
                .flex_none()
                .text_color(cx.theme().muted_foreground)
                .child(when.to_string()),
        )
        .into_any_element()
}

fn jump_icon(cx: &App) -> AnyElement {
    div()
        .flex_none()
        .mt_1()
        .child(
            Icon::new(gpui_kit::assets::IconName::CornerDownLeft)
                .xsmall()
                .text_color(cx.theme().muted_foreground.opacity(0.6)),
        )
        .into_any_element()
}

fn diff_icon(cx: &App) -> AnyElement {
    div()
        .flex_none()
        .mt_1()
        .child(
            Icon::new(gpui_kit::assets::IconName::FileDiff)
                .xsmall()
                .text_color(cx.theme().muted_foreground.opacity(0.6)),
        )
        .into_any_element()
}

fn last_visit_divider(cx: &App) -> AnyElement {
    h_flex()
        .px_3()
        .py_1p5()
        .gap_2()
        .text_xs()
        .font_medium()
        .text_color(cx.theme().primary)
        .child(div().flex_1().h_px().bg(cx.theme().primary.opacity(0.5)))
        .child("your last visit")
        .child(div().flex_1().h_px().bg(cx.theme().primary.opacity(0.5)))
        .into_any_element()
}

fn section_header(title: &'static str, detail: String, cx: &Context<Review>) -> AnyElement {
    h_flex()
        .h_9()
        .items_end()
        .pb_1p5()
        .px_3()
        .gap_2()
        .flex_none()
        .text_xs()
        .font_medium()
        .text_color(cx.theme().muted_foreground)
        .child(div().text_color(cx.theme().foreground).child(title))
        .child(
            div()
                .text_color(cx.theme().muted_foreground.opacity(0.7))
                .child(detail),
        )
        .into_any_element()
}
