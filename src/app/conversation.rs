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
use crate::format::{first_line, plural, relative, short_sha, split_path, truncate};
use crate::model::{Comment, Commit, ForcePush, Note, Review as PullReview, ReviewState, Thread};
use crate::session::Revision;
use crate::session::{self, TimelineItem};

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

    fn render_note_row(&self, note: &Note, cx: &Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note_id = note.id;
        let location = note.at.as_ref().map(|at| {
            let (_, name) = split_path(&at.path);
            match &at.on {
                Some(on) => format!("{name}:{} in {}", at.line, short_sha(on.commit(at.side))),
                None => format!("{name}:{}", at.line),
            }
        });
        let on_lines = location.is_some();
        row(
            SharedString::from(format!("private-note-{note_id}")),
            false,
            false,
            cx,
        )
        .when(!on_lines, |this| this.cursor_default())
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .text_color(cx.theme().foreground.opacity(0.7))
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
                                .text_color(muted)
                                .truncate()
                                .min_w_0()
                                .child(location.unwrap_or_default()),
                        )
                        .child(div().flex_1())
                        .child(div().text_color(muted).child(relative(note.created_at))),
                )
                // A note on lines is a line here and in full in the diff; one
                // on the pull request has nowhere else to be read.
                .child(body_preview(
                    format!("private-note-body-{note_id}"),
                    &note.body,
                    !on_lines,
                    cx,
                )),
        )
        .child(if on_lines {
            jump_icon(cx)
        } else {
            Button::new(SharedString::from(format!("delete-private-note-{note_id}")))
                .ghost()
                .xsmall()
                .icon(gpui_kit::assets::IconName::Trash)
                .tooltip("Delete note")
                .on_click(
                    cx.listener(move |this, _, window, cx| this.delete_note(note_id, window, cx)),
                )
                .into_any_element()
        })
        .when(on_lines, |this| {
            this.on_click(
                cx.listener(move |this, _, window, cx| this.jump_to_note(note_id, window, cx)),
            )
        })
        .into_any_element()
    }

    pub fn render_conversation(
        &mut self,
        _window: &mut Window,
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

        let mut thread_rows: Vec<AnyElement> = Vec::new();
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
            thread_rows.push(
                row(
                    SharedString::from(format!("open-thread-{}", thread.node_id)),
                    self.thread_cursor == Some(ix),
                    fresh,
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
                                .child(truncate(first_line(&first.body), 110)),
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
            );
        }

        let events = group_events(self, session::timeline(&loaded.pull));
        let mut activity_rows: Vec<AnyElement> = Vec::new();
        let mut divider_done = since.is_none();
        for (ix, event) in events.iter().enumerate() {
            let at = event.at();
            let fresh = is_new(at, event.actor());
            if !divider_done && !fresh {
                if ix > 0 {
                    activity_rows.push(last_visit_divider(cx));
                }
                divider_done = true;
            }
            activity_rows.push(self.render_event(ix, event, fresh, cx));
        }

        let mut rows: Vec<AnyElement> = Vec::new();
        if !self.notes.is_empty() {
            rows.push(section_header(
                "Private notes",
                format!("{} · only on this machine", self.notes.len()),
                cx,
            ));
            // Notes on the pull request first, then the ones on lines.
            let (on_pull, on_lines): (Vec<_>, Vec<_>) =
                self.notes.iter().partition(|note| note.at.is_none());
            for note in on_pull.into_iter().chain(on_lines) {
                rows.push(self.render_note_row(note, cx));
            }
        }
        rows.push(section_header(
            "Open threads",
            format!("{}", thread_rows.len()),
            cx,
        ));
        if thread_rows.is_empty() {
            rows.push(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child("Nothing unresolved")
                    .into_any_element(),
            );
        }
        rows.extend(thread_rows);
        let activity_start = rows.len();
        rows.push(section_header("Activity", String::new(), cx));
        rows.extend(activity_rows);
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
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let id = SharedString::from(format!("activity-{ix}"));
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
                let from = commits.first().and_then(|c| c.parent.clone());
                let to = commits.last().map(|c| c.sha.clone());
                row(id, false, fresh, cx)
                    .when_some(from.zip(to), |this, (from, to)| {
                        let revision = Revision::Push {
                            from,
                            to,
                            author: author.clone(),
                            count: commits.len(),
                        };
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
            Event::ForcePush(f) => row(id, false, fresh, cx)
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
                row(id, false, fresh, cx)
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
                row(id, false, fresh, cx)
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
                row(id, self.thread_cursor == Some(thread_ix), fresh, cx)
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
                                    .child(truncate(first_line(&comment.body), 140)),
                            ),
                    )
                    .child(jump_icon(cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.jump_to_thread(thread_ix, cx)))
                    .into_any_element()
            }
        }
    }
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
            .child(truncate(first_line(body), 160))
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
