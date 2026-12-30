use std::collections::{HashMap, HashSet};

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, diff::DiffLinePosition, h_flex,
    scroll::ScrollableElement as _, v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, FocusHandle, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, prelude::FluentBuilder as _,
};
use jiff::Timestamp;

use super::files::counts;
use super::reactions::{reaction_picker, reaction_pills};
use super::review::{Review, diff_side};
use crate::format::{count, preview, relative, short_sha, split_path};
use crate::model::{
    Comment, Commit, CommitRange, ForcePush, Note, PullRequest, ReviewState, Seen, Side, Thread,
};
use crate::session::Revision;

/// The lists in the sidebar that the arrow keys move through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Activity,
    Comments,
}

/// A row of one of them that the arrow keys stop on.
#[derive(Clone, Debug, PartialEq)]
pub enum RowKey {
    Note(i64),
    /// A pending comment.
    Draft(i64),
    Thread(usize),
    /// One comment of a thread, by its id.
    ThreadComment {
        thread_ix: usize,
        id: u64,
    },
    /// A review or a comment on the pull request, which opens in place.
    Body(u64),
    /// Something that can be shown as a diff of its own.
    Revision(Revision),
}

/// Where the arrow keys are in a list, and what they move through.
pub struct ListNav {
    pub focus: FocusHandle,
    pub scroll: ScrollHandle,
    pub cursor: Option<RowKey>,
    /// The rows as last drawn, each with its place among everything in the
    /// list.
    rows: Vec<(RowKey, usize)>,
}

impl ListNav {
    pub fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            scroll: ScrollHandle::new(),
            cursor: None,
            rows: Vec::new(),
        }
    }

    /// Moves the cursor up or down a row and scrolls to it.
    fn step(&mut self, direction: isize) -> Option<RowKey> {
        let last = self.rows.len().checked_sub(1)?;
        let current = self
            .cursor
            .as_ref()
            .and_then(|cursor| self.rows.iter().position(|(key, _)| key == cursor));
        let ix = match current {
            Some(ix) => ix.saturating_add_signed(direction).min(last),
            None if direction < 0 => last,
            None => 0,
        };
        let (key, element) = self.rows[ix].clone();
        self.scroll.scroll_to_item(element);
        self.cursor = Some(key.clone());
        Some(key)
    }

    /// Scrolls to the row the cursor is on, if it is in the list.
    pub(super) fn reveal_cursor(&self) {
        let row = self
            .rows
            .iter()
            .find(|(key, _)| Some(key) == self.cursor.as_ref());
        if let Some((_, element)) = row {
            self.scroll.scroll_to_item(*element);
        }
    }
}

/// A comment on the diff, as part of what happened.
#[derive(Clone, Debug)]
pub(super) struct DiffComment {
    pub thread_ix: usize,
    pub comment: Comment,
    pub reply: bool,
}

/// Something that happened on a pull request.
#[derive(Clone, Debug)]
pub(super) enum Event {
    /// Commits one person pushed together, each with its place in the pull
    /// request.
    Push {
        author: String,
        commits: Vec<(usize, Commit)>,
        at: Timestamp,
    },
    ForcePush(ForcePush),
    /// A review and the comments sent with it. A comment or a reply sent on
    /// its own is a review too, with nothing else to it.
    Review {
        id: Option<u64>,
        author: String,
        state: ReviewState,
        body: String,
        at: Timestamp,
        comments: Vec<DiffComment>,
    },
    Comment(Comment),
}

impl Event {
    pub fn at(&self) -> Timestamp {
        match self {
            Event::Push { at, .. } | Event::Review { at, .. } => *at,
            Event::ForcePush(f) => f.at,
            Event::Comment(c) => c.created_at,
        }
    }

    fn actor(&self) -> &str {
        match self {
            Event::Push { author, .. } | Event::Review { author, .. } => author,
            Event::ForcePush(f) => &f.actor,
            Event::Comment(c) => &c.author,
        }
    }

    /// Whether this is one comment on the diff and nothing more.
    fn lone_comment(&self) -> Option<&DiffComment> {
        match self {
            Event::Review {
                state: ReviewState::Commented,
                body,
                comments,
                ..
            } if body.trim().is_empty() && comments.len() == 1 => comments.first(),
            _ => None,
        }
    }
}

/// How long one person can go between commits for them to count as one push.
const PUSH_GAP_SECONDS: i64 = 6 * 3600;

/// Everything that happened on a pull request, oldest first, which the list
/// shows the other way around. Commits are gathered into pushes, which end
/// wherever anything else happened, and the comments of a review are kept
/// with it.
pub(super) fn events(pull: &PullRequest, threads: &[Thread]) -> Vec<Event> {
    let submitted: HashSet<u64> = pull
        .reviews
        .iter()
        .filter(|r| r.submitted_at.is_some())
        .map(|r| r.id)
        .collect();
    let mut by_review: HashMap<u64, Vec<DiffComment>> = HashMap::new();
    let mut events: Vec<Event> = Vec::new();
    for (index, commit) in pull.commits.iter().enumerate() {
        events.push(Event::Push {
            author: commit.author.clone(),
            at: commit.date,
            commits: vec![(index, commit.clone())],
        });
    }
    for (thread_ix, thread) in threads.iter().enumerate() {
        for (ix, comment) in thread.comments.iter().enumerate() {
            let comment = DiffComment {
                thread_ix,
                comment: comment.clone(),
                reply: ix > 0,
            };
            match comment
                .comment
                .review_id
                .filter(|id| submitted.contains(id))
            {
                Some(id) => by_review.entry(id).or_default().push(comment),
                // Nothing says which review it came with, so it stands alone.
                None => events.push(Event::Review {
                    id: None,
                    author: comment.comment.author.clone(),
                    state: ReviewState::Commented,
                    body: String::new(),
                    at: comment.comment.created_at,
                    comments: vec![comment],
                }),
            }
        }
    }
    for review in &pull.reviews {
        let Some(at) = review.submitted_at else {
            continue;
        };
        let mut comments = by_review.remove(&review.id).unwrap_or_default();
        comments.sort_by_key(|c| c.comment.created_at);
        let empty = review.state == ReviewState::Commented
            && review.body.trim().is_empty()
            && comments.is_empty();
        if !empty {
            events.push(Event::Review {
                id: Some(review.id),
                author: review.author.clone(),
                state: review.state,
                body: review.body.clone(),
                at,
                comments,
            });
        }
    }
    events.extend(pull.force_pushes.iter().cloned().map(Event::ForcePush));
    events.extend(pull.comments.iter().cloned().map(Event::Comment));
    events.sort_by_key(Event::at);

    let mut grouped: Vec<Event> = Vec::new();
    for event in events {
        if let Event::Push {
            author,
            commits,
            at,
        } = &event
            && let Some(Event::Push {
                author: last_author,
                commits: last_commits,
                at: last_at,
            }) = grouped.last_mut()
            && last_author == author
            && at.duration_since(*last_at).as_secs() < PUSH_GAP_SECONDS
        {
            *last_at = *at;
            last_commits.extend(commits.iter().cloned());
            continue;
        }
        grouped.push(event);
    }
    grouped
}

fn thread_target(thread: &Thread) -> Option<DiffLinePosition> {
    thread.line.map(|line| {
        DiffLinePosition::new(thread.path.clone(), diff_side(thread.side), line as usize)
    })
}

/// Where a thread is, as shown beside a comment on it.
fn thread_location(thread: &Thread) -> String {
    let (_, name) = split_path(&thread.path);
    match thread.line {
        Some(line) => format!("{name}:{line}"),
        None => format!("{name} · outdated"),
    }
}

impl Review {
    pub(super) fn nav(&self, list: List) -> &ListNav {
        match list {
            List::Activity => &self.activity,
            List::Comments => &self.comment_list,
        }
    }

    fn nav_mut(&mut self, list: List) -> &mut ListNav {
        match list {
            List::Activity => &mut self.activity,
            List::Comments => &mut self.comment_list,
        }
    }

    /// The list the keyboard is in, if it is in one.
    pub fn focused_list(&self, window: &Window) -> Option<List> {
        [List::Activity, List::Comments]
            .into_iter()
            .find(|list| self.nav(*list).focus.is_focused(window))
    }

    /// Whether the reviewer has yet to go to something.
    pub(super) fn unseen(&self, what: &Seen) -> bool {
        !self.seen.contains(&what.key())
    }

    pub(super) fn unseen_comment(&self, comment: &Comment) -> bool {
        self.unseen(&Seen::Comment(comment.node_id.clone()))
    }

    /// Stops things counting as new, now and on later visits. Returns
    /// whether any of them still did.
    pub(super) fn see(&mut self, what: impl IntoIterator<Item = Seen>) -> bool {
        let mut what: Vec<Seen> = what.into_iter().collect();
        what.retain(|seen| self.seen.insert(seen.key()));
        if what.is_empty() {
            return false;
        }
        if let Err(error) = self.store.mark_seen(&self.reference, &what) {
            log::warn!("saving what was seen failed: {error:#}");
        }
        true
    }

    /// Every comment of a thread is read with it.
    pub(super) fn see_thread(&mut self, node_id: &str) -> bool {
        let thread = self.threads.iter().find(|t| t.node_id == node_id);
        let comments = thread.map(|t| t.comments.as_slice()).unwrap_or_default();
        let seen: Vec<Seen> = comments
            .iter()
            .map(|c| Seen::Comment(c.node_id.clone()))
            .collect();
        self.see(seen)
    }

    /// Scrolling the diff takes the threads that were on screen as read.
    pub(super) fn see_threads_in_view(&mut self, cx: &mut Context<Self>) {
        let in_view = self.threads_in_view.borrow().clone();
        let mut any = false;
        for node_id in in_view {
            any |= self.see_thread(&node_id);
        }
        if any {
            cx.notify();
        }
    }

    /// Going to a row of a list is seeing what it is a row for.
    pub(super) fn see_row(&mut self, key: &RowKey) {
        let pull = self.loaded.as_ref().map(|loaded| &loaded.pull);
        let seen: Vec<Seen> = match key {
            RowKey::Note(_) | RowKey::Draft(_) => return,
            RowKey::Thread(ix) | RowKey::ThreadComment { thread_ix: ix, .. } => {
                let Some(node_id) = self.threads.get(*ix).map(|t| t.node_id.clone()) else {
                    return;
                };
                self.see_thread(&node_id);
                return;
            }
            // A review, or a comment on the pull request with that id.
            RowKey::Body(id) => {
                let comments = pull.into_iter().flat_map(|pull| pull.comments.iter());
                let comments = comments.filter(|c| c.id == *id);
                let comments = comments.map(|c| Seen::Comment(c.node_id.clone()));
                comments.chain([Seen::Review(*id)]).collect()
            }
            RowKey::Revision(Revision::Commit { commit, .. }) => {
                vec![Seen::Commit(commit.sha.clone())]
            }
            RowKey::Revision(Revision::Push { from, to, .. }) => {
                let commits = pull.map(|pull| pull.commits.as_slice()).unwrap_or_default();
                let first = commits.iter().position(|c| c.parent.as_ref() == Some(from));
                let last = commits.iter().position(|c| &c.sha == to);
                match (first, last) {
                    (Some(first), Some(last)) if first <= last => commits[first..=last]
                        .iter()
                        .map(|c| Seen::Commit(c.sha.clone()))
                        .collect(),
                    _ => return,
                }
            }
            RowKey::Revision(Revision::ForcePush(push)) => {
                vec![Seen::ForcePush(push.after.clone())]
            }
            // Everything the commits since then changed, in one diff.
            RowKey::Revision(Revision::SinceLastVisit { .. }) => {
                let since = self
                    .loaded
                    .as_ref()
                    .and_then(|l| l.visit.previous_opened_at);
                let (Some(pull), Some(since)) = (pull, since) else {
                    return;
                };
                let commits = pull.commits.iter().filter(|c| c.date > since);
                let pushes = pull.force_pushes.iter().filter(|f| f.at > since);
                commits
                    .map(|c| Seen::Commit(c.sha.clone()))
                    .chain(pushes.map(|f| Seen::ForcePush(f.after.clone())))
                    .collect()
            }
        };
        self.see(seen);
    }

    pub(super) fn toggle_body(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.expanded_activity.remove(&id) {
            self.expanded_activity.insert(id);
        }
        cx.notify();
    }

    /// Moves the arrow keys' row up or down, and takes the diff along to a
    /// thread, a note or a pending comment.
    pub fn move_list(
        &mut self,
        list: List,
        direction: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = self.nav_mut(list).step(direction);
        if let Some(key) = &row {
            self.see_row(key);
        }
        match row {
            Some(RowKey::Note(id)) => self.jump_to_note(id, window, cx),
            Some(RowKey::Draft(id)) => self.jump_to_draft(id, window, cx),
            Some(RowKey::Thread(thread_ix) | RowKey::ThreadComment { thread_ix, .. }) => {
                self.jump_to_thread(thread_ix, cx)
            }
            // A diff of its own takes loading, so it waits to be asked for.
            Some(RowKey::Body(_) | RowKey::Revision(_)) | None => {}
        }
        cx.notify();
    }

    /// Does what a click on the arrow keys' row would.
    pub fn confirm_list(&mut self, list: List, window: &mut Window, cx: &mut Context<Self>) {
        match self.nav(list).cursor.clone() {
            Some(RowKey::Note(id)) => {
                self.jump_to_note(id, window, cx);
                self.focus_diff(window, cx);
            }
            Some(RowKey::Draft(id)) => {
                self.jump_to_draft(id, window, cx);
                self.focus_diff(window, cx);
            }
            Some(RowKey::Thread(thread_ix) | RowKey::ThreadComment { thread_ix, .. }) => {
                self.jump_to_thread(thread_ix, cx);
                self.focus_diff(window, cx);
            }
            Some(RowKey::Body(id)) => self.toggle_body(id, cx),
            Some(RowKey::Revision(revision)) => self.show_revision(revision, window, cx),
            None => {}
        }
    }

    /// A row of a list, marked when the arrow keys are on it or when it is
    /// `active`: what the diff is showing.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn row(
        &self,
        list: List,
        key: RowKey,
        id: SharedString,
        active: bool,
        fresh: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let nav = self.nav(list);
        let on = nav.cursor.as_ref() == Some(&key);
        let focused = nav.focus.is_focused(window) && window.last_input_was_keyboard();
        row(id, active || on, fresh, cx)
            .relative()
            .when(active || (on && focused), |this| this.child(cursor_bar(cx)))
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.see_row(&key);
                    this.nav_mut(list).cursor = Some(key.clone());
                    cx.notify();
                }),
            )
    }

    /// A row for something that can be shown as a diff of its own, which a
    /// click shows. It is marked while that is the diff on screen.
    fn revision_row(
        &self,
        revision: &Revision,
        id: SharedString,
        fresh: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> (RowKey, gpui_kit::Stateful<gpui_kit::Div>) {
        let key = RowKey::Revision(revision.clone());
        let shown = self.revision() == Some(revision);
        let revision = revision.clone();
        let row = self
            .row(List::Activity, key.clone(), id, shown, fresh, window, cx)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_revision(revision.clone(), window, cx)
            }));
        (key, row)
    }

    /// The scrolling part of a list, which remembers its rows for the arrow
    /// keys.
    pub(super) fn render_list(
        &mut self,
        list: List,
        rows: Vec<(Option<RowKey>, AnyElement)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (keys, rows): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        let nav = self.nav_mut(list);
        nav.rows = keys
            .into_iter()
            .enumerate()
            .filter_map(|(element, key)| Some((key?, element)))
            .collect();
        let scroll = nav.scroll.clone();
        v_flex()
            .id(match list {
                List::Activity => "activity-scroll",
                List::Comments => "comments-scroll",
            })
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .pb_4()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .track_focus(&nav.focus)
            .key_context("OgreList")
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(move |this, _, window, cx| this.nav(list).focus.focus(window, cx)),
            )
            .children(rows)
            .vertical_scrollbar(&scroll)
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

    /// Shows the lines a private note is about.
    pub(super) fn jump_to_note(
        &mut self,
        note_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let note = self.notes.iter().find(|n| n.id == note_id);
        if let Some(at) = note.map(|n| n.at.clone()) {
            self.jump_to_lines(
                &at.path,
                at.side,
                at.line,
                at.on.as_ref(),
                "note",
                window,
                cx,
            );
        }
    }

    /// Shows the lines a pending comment is on, or the thread it replies to.
    pub(super) fn jump_to_draft(
        &mut self,
        draft_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.drafts.iter().find(|d| d.id == draft_id).cloned() else {
            return;
        };
        if let Some(node_id) = &draft.reply_to {
            if let Some(ix) = self.threads.iter().position(|t| &t.node_id == node_id) {
                self.jump_to_thread(ix, cx);
            }
            return;
        }
        let on = draft.on.as_ref();
        self.jump_to_lines(
            &draft.path,
            draft.side,
            draft.line,
            on,
            "comment",
            window,
            cx,
        );
    }

    /// Shows a line that something was written on, going to the diff it was
    /// written on if that isn't the one on screen.
    #[allow(clippy::too_many_arguments)]
    fn jump_to_lines(
        &mut self,
        path: &str,
        side: Side,
        line: u64,
        on: Option<&CommitRange>,
        what: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = DiffLinePosition::new(path.to_string(), diff_side(side), line as usize);
        let on_screen = |this: &Self| this.shown_commits().is_some_and(|s| s.has_line(side, on));
        if !on_screen(self) {
            let Some(on) = on else {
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
                    "That {what} is on commit {}, which is no longer in the pull request",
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

    pub(super) fn render_note_row(
        &self,
        note: &Note,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note_id = note.id;
        let at = &note.at;
        let (_, name) = split_path(&at.path);
        let location = match &at.on {
            Some(on) => format!("{name}:{} in {}", at.line, short_sha(on.commit(at.side))),
            None => format!("{name}:{}", at.line),
        };
        // The note is in full in the diff, where a click takes you.
        let body = div()
            .text_sm()
            .text_color(cx.theme().foreground.opacity(0.85))
            .child(preview(&note.body, 160));
        self.row(
            List::Comments,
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
        .child(jump_icon(cx))
        .on_click(cx.listener(move |this, _, window, cx| this.jump_to_note(note_id, window, cx)))
        .into_any_element()
    }

    pub fn render_activity(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(loaded) = self.loaded.clone() else {
            return div().into_any_element();
        };
        let since = loaded.visit.previous_opened_at;
        let viewer = loaded.pull.viewer.clone();
        let muted = cx.theme().muted_foreground;
        let events = events(&loaded.pull, &self.threads);
        let since_last_visit = self
            .revisions()
            .into_iter()
            .find(|r| matches!(r, Revision::SinceLastVisit { .. }));

        // Newest first, with the line under whatever is new.
        let mut rows: Vec<(Option<RowKey>, AnyElement)> = Vec::new();
        let mut any_new = false;
        let mut divided = false;
        for event in events.iter().rev() {
            let new = since.is_some_and(|s| event.at() > s);
            if !new && any_new && !divided {
                divided = true;
                rows.push(self.render_last_visit(since_last_visit.clone(), window, cx));
            }
            any_new |= new;
            let theirs = new && event.actor() != viewer;
            self.render_event(&mut rows, event, theirs, window, cx);
        }
        if rows.is_empty() {
            rows.push(plain(empty_message("Nothing has happened yet", cx)));
        }
        // Opens on the latest, which is where anything new is.
        if std::mem::take(&mut self.activity_placed) {
            self.activity.scroll.scroll_to_top_of_item(0);
        }

        let (additions, deletions) = loaded
            .files
            .iter()
            .fold((0, 0), |(a, d), f| (a + f.additions, d + f.deletions));
        let whole = h_flex()
            .id("activity-all-changes")
            .h_7()
            .mx_1()
            .mb_1()
            .px_2()
            .gap_2()
            .flex_none()
            .text_sm()
            .rounded_sm()
            .when(self.shown.is_none(), |this| this.bg(cx.theme().list_active))
            .hover(|this| this.bg(cx.theme().list_hover))
            .cursor_pointer()
            .child(
                Icon::new(gpui_kit::assets::IconName::GitCompareArrows)
                    .xsmall()
                    .text_color(muted),
            )
            .child(div().flex_1().min_w_0().truncate().child("All changes"))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(muted)
                    .child(count(loaded.pull.commits.len(), "commit")),
            )
            .child(counts(additions, deletions, cx))
            .on_click(cx.listener(|this, _, window, cx| this.exit_revision(window, cx)));
        v_flex()
            .size_full()
            .min_h_0()
            .child(whole)
            .child(div().h_px().flex_none().bg(cx.theme().sidebar_border))
            .child(self.render_list(List::Activity, rows, cx))
            .into_any_element()
    }

    /// The line between what was there on the last visit and what is new,
    /// which shows what the new commits changed.
    fn render_last_visit(
        &self,
        since: Option<Revision>,
        window: &Window,
        cx: &Context<Self>,
    ) -> (Option<RowKey>, AnyElement) {
        let primary = cx.theme().primary;
        let line = || div().flex_1().h_px().bg(primary.opacity(0.5));
        let label = h_flex()
            .flex_1()
            .gap_2()
            .text_xs()
            .font_medium()
            .text_color(primary)
            .child(line())
            .child(match since {
                Some(_) => "your last visit · show what changed",
                None => "your last visit",
            })
            .child(line());
        let Some(since) = since else {
            return plain(label.px_3().py_1p5().into_any_element());
        };
        let (key, row) = self.revision_row(&since, "activity-last-visit".into(), false, window, cx);
        let row = row.py_1p5().items_center().child(label);
        (Some(key), row.into_any_element())
    }

    /// The rows for something that happened. Those of them that are `new`,
    /// someone else's since the last visit, are marked until the reviewer
    /// has been to them.
    fn render_event(
        &self,
        rows: &mut Vec<(Option<RowKey>, AnyElement)>,
        event: &Event,
        new: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let muted = cx.theme().muted_foreground;
        let fresh_commit = |commit: &Commit| new && self.unseen(&Seen::Commit(commit.sha.clone()));
        let fresh_comment = |comment: &DiffComment| new && self.unseen_comment(&comment.comment);
        let when = relative(event.at());
        match event {
            Event::Push {
                author, commits, ..
            } => {
                let icon = event_icon(
                    Icon::new(gpui_kit::assets::IconName::GitCommitHorizontal),
                    muted,
                    cx,
                );
                // One commit is its own row. Several are listed under a row
                // for all of them together.
                if let [(index, commit)] = commits.as_slice() {
                    let revision = Revision::Commit {
                        index: *index,
                        commit: commit.clone(),
                    };
                    let id = SharedString::from(format!("activity-commit-{}", commit.sha));
                    let fresh = fresh_commit(commit);
                    let (key, row) = self.revision_row(&revision, id, fresh, window, cx);
                    let row = row
                        .child(icon)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(event_title(author, "pushed a commit", &when, cx))
                                .child(commit_line(commit, cx)),
                        )
                        .child(diff_icon(cx));
                    rows.push((Some(key), row.into_any_element()));
                    return;
                }
                let (Some((_, first)), Some((_, last))) = (commits.first(), commits.last()) else {
                    return;
                };
                let what = format!("pushed {}", count(commits.len(), "commit"));
                let title = v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(event_title(author, &what, &when, cx));
                let id = SharedString::from(format!("activity-push-{}", last.sha));
                let fresh = commits.iter().any(|(_, commit)| fresh_commit(commit));
                match &first.parent {
                    Some(parent) => {
                        let revision = Revision::Push {
                            from: parent.clone(),
                            to: last.sha.clone(),
                            author: author.clone(),
                            count: commits.len(),
                        };
                        let (key, row) = self.revision_row(&revision, id, fresh, window, cx);
                        let row = row.child(icon).child(title).child(diff_icon(cx));
                        rows.push((Some(key), row.into_any_element()));
                    }
                    None => rows.push(plain(
                        row(id, false, fresh, cx)
                            .child(icon)
                            .child(title)
                            .into_any_element(),
                    )),
                }
                for (index, commit) in commits {
                    let revision = Revision::Commit {
                        index: *index,
                        commit: commit.clone(),
                    };
                    let id = SharedString::from(format!("activity-commit-{}", commit.sha));
                    let fresh = fresh_commit(commit);
                    let (key, row) = self.revision_row(&revision, id, fresh, window, cx);
                    let row = row
                        .py_1()
                        .child(div().flex_1().min_w_0().child(commit_line(commit, cx)));
                    rows.push((Some(key), indented(row.into_any_element(), cx)));
                }
            }
            Event::ForcePush(f) => {
                let revision = Revision::ForcePush(f.clone());
                let id = SharedString::from(format!("activity-force-push-{}", f.after));
                let fresh = new && self.unseen(&Seen::ForcePush(f.after.clone()));
                let (key, row) = self.revision_row(&revision, id, fresh, window, cx);
                let row = row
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
                    .child(diff_icon(cx));
                rows.push((Some(key), row.into_any_element()));
            }
            Event::Review {
                id,
                author,
                state,
                body,
                at,
                comments,
            } => {
                if let Some(comment) = event.lone_comment() {
                    let fresh = fresh_comment(comment);
                    rows.push(self.render_diff_comment(comment, true, fresh, window, cx));
                    return;
                }
                let id = id.unwrap_or_default();
                // With nothing of its own to read, a review is as new as
                // the comments under it.
                let fresh = if body.trim().is_empty() && !comments.is_empty() {
                    comments.iter().any(fresh_comment)
                } else {
                    new && self.unseen(&Seen::Review(id))
                };
                rows.push(self.render_review(
                    List::Activity,
                    id,
                    author,
                    *state,
                    body,
                    comments.len(),
                    *at,
                    fresh,
                    window,
                    cx,
                ));
                for comment in comments {
                    let fresh = fresh_comment(comment);
                    let (key, row) = self.render_diff_comment(comment, false, fresh, window, cx);
                    rows.push((key, indented(row, cx)));
                }
            }
            Event::Comment(c) => {
                let fresh = new && self.unseen_comment(c);
                rows.push(self.render_pull_comment(List::Activity, c, fresh, window, cx))
            }
        }
    }

    /// A review as a whole: who, what they decided, and what they wrote
    /// about the pull request, if anything.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_review(
        &self,
        list: List,
        id: u64,
        author: &str,
        state: ReviewState,
        body: &str,
        comments: usize,
        at: Timestamp,
        fresh: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> (Option<RowKey>, AnyElement) {
        let muted = cx.theme().muted_foreground;
        let (icon, color, verb) = match state {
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
        let has_body = !body.trim().is_empty();
        let what = match comments {
            0 => verb.to_string(),
            n if verb == "reviewed" && !has_body => format!("left {}", count(n, "comment")),
            n => format!("{verb} · {}", count(n, "comment")),
        };
        let title = v_flex()
            .flex_1()
            .min_w_0()
            .gap_0p5()
            .child(event_title(author, &what, &relative(at), cx))
            .when(has_body, |this| {
                this.child(body_preview(
                    format!("review-body-{id}"),
                    body,
                    self.expanded_activity.contains(&id),
                    cx,
                ))
            });
        let element_id = SharedString::from(format!("review-{id}-{}", at.as_second()));
        if !has_body {
            // Nothing opens, but a click still takes it as read.
            return plain(
                row(element_id, false, fresh, cx)
                    .child(event_icon(icon, color, cx))
                    .child(title)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.see_row(&RowKey::Body(id));
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let key = RowKey::Body(id);
        let row = self
            .row(list, key.clone(), element_id, false, fresh, window, cx)
            .child(event_icon(icon, color, cx))
            .child(title)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_body(id, cx)));
        (Some(key), row.into_any_element())
    }

    /// A comment on the pull request as a whole.
    pub(super) fn render_pull_comment(
        &self,
        list: List,
        comment: &Comment,
        fresh: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (Option<RowKey>, AnyElement) {
        let id = comment.id;
        let key = RowKey::Body(id);
        let review = cx.entity().downgrade();
        let element_id = SharedString::from(format!("comment-{id}"));
        let row = self
            .row(list, key.clone(), element_id, false, fresh, window, cx)
            .child(event_icon(
                Icon::new(gpui_kit::assets::IconName::MessageSquare),
                cx.theme().muted_foreground,
                cx,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(event_title(
                        &comment.author,
                        "commented",
                        &relative(comment.created_at),
                        cx,
                    ))
                    .child(body_preview(
                        format!("comment-body-{id}"),
                        &comment.body,
                        self.expanded_activity.contains(&id),
                        cx,
                    ))
                    .children(reaction_pills(&review, comment, cx)),
            )
            .child(reaction_picker(&review, comment, cx))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_body(id, cx)));
        (Some(key), row.into_any_element())
    }

    /// A comment on the diff. On its own it says who wrote it; under its
    /// review it doesn't need to.
    fn render_diff_comment(
        &self,
        comment: &DiffComment,
        alone: bool,
        fresh: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> (Option<RowKey>, AnyElement) {
        let muted = cx.theme().muted_foreground;
        let thread_ix = comment.thread_ix;
        let Some(thread) = self.threads.get(thread_ix) else {
            return plain(div().into_any_element());
        };
        let key = RowKey::ThreadComment {
            thread_ix,
            id: comment.comment.id,
        };
        let location = div()
            .font_family(cx.theme().mono_font_family.clone())
            .text_color(muted)
            .truncate()
            .min_w_0()
            .child(thread_location(thread));
        let verb = if comment.reply {
            "replied on"
        } else {
            "commented on"
        };
        let heading = h_flex().gap_1p5().text_xs().min_w_0();
        let heading = if alone {
            heading
                .child(
                    div()
                        .flex_none()
                        .font_medium()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child(comment.comment.author.clone()),
                )
                // There isn't room to say both, and that it's settled is
                // the one that matters.
                .when(!thread.resolved, |this| {
                    this.child(div().flex_none().text_color(muted).child(verb))
                })
                .child(location)
                .when(thread.resolved, |this| {
                    this.child(div().flex_none().text_color(muted).child("· resolved"))
                })
                .child(div().flex_1())
                .child(
                    div()
                        .flex_none()
                        .text_color(muted)
                        .child(relative(comment.comment.created_at)),
                )
        } else {
            heading
                .child(location)
                .when(comment.reply, |this| {
                    this.child(div().flex_none().text_color(muted).child("· reply"))
                })
                .when(thread.resolved, |this| {
                    this.child(div().flex_none().text_color(muted).child("· resolved"))
                })
        };
        let id = SharedString::from(format!("activity-thread-comment-{}", comment.comment.id));
        let active = self.thread_cursor == Some(thread_ix);
        let row = self
            .row(List::Activity, key.clone(), id, active, fresh, window, cx)
            // Settled, so it stands back from what is still open.
            .when(thread.resolved, |this| this.opacity(0.55))
            .when(alone, |this| {
                this.child(event_icon(
                    if thread.resolved {
                        Icon::new(IconName::CircleCheck)
                    } else if comment.reply {
                        Icon::new(gpui_kit::assets::IconName::Reply)
                    } else {
                        Icon::new(gpui_kit::assets::IconName::MessageSquarePlus)
                    },
                    if thread.resolved {
                        muted
                    } else {
                        cx.theme().info
                    },
                    cx,
                ))
            })
            .child(
                v_flex().flex_1().min_w_0().gap_0p5().child(heading).child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().foreground.opacity(0.85))
                        .child(preview(&comment.comment.body, 140)),
                ),
            )
            .child(jump_icon(cx))
            .on_click(cx.listener(move |this, _, _, cx| this.jump_to_thread(thread_ix, cx)));
        (Some(key), row.into_any_element())
    }
}

/// A commit in a line: its hash and what it says it does.
fn commit_line(commit: &Commit, cx: &App) -> AnyElement {
    h_flex()
        .gap_2()
        .min_w_0()
        .text_xs()
        .child(
            div()
                .flex_none()
                .font_family(cx.theme().mono_font_family.clone())
                .text_color(cx.theme().muted_foreground)
                .child(short_sha(&commit.sha).to_string()),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(cx.theme().foreground.opacity(0.85))
                .child(commit.headline.clone()),
        )
        .into_any_element()
}

/// What a list says when there is nothing in it.
pub(super) fn empty_message(text: &'static str, cx: &App) -> AnyElement {
    div()
        .px_3()
        .py_2()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text)
        .into_any_element()
}

/// The mark down the left of the row the arrow keys are on.
pub(super) fn cursor_bar(cx: &App) -> gpui_kit::Div {
    div()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w_0p5()
        .bg(cx.theme().list_active_border)
}

/// A row set in under the row it belongs to.
pub(super) fn indented(row: AnyElement, cx: &App) -> AnyElement {
    div()
        .w_full()
        .pl_3()
        .border_l_2()
        .border_color(cx.theme().sidebar_border)
        .child(row)
        .into_any_element()
}

/// A row the arrow keys pass over.
pub(super) fn plain(element: AnyElement) -> (Option<RowKey>, AnyElement) {
    (None, element)
}

pub(super) fn row(
    id: SharedString,
    active: bool,
    fresh: bool,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .w_full()
        .px_3()
        .py_2()
        .gap_2p5()
        .items_start()
        .border_b_1()
        .border_color(cx.theme().sidebar_border)
        .relative()
        .when(active, |this| this.bg(cx.theme().list_active))
        .when(fresh, |this| this.child(fresh_dot(cx)))
        .hover(|this| this.bg(cx.theme().list_hover))
        .cursor_pointer()
}

/// The mark on a row for something new that the reviewer hasn't been to. A
/// dot in the margin, so that it can't be taken for the bar that marks the
/// row the diff is on.
fn fresh_dot(cx: &App) -> gpui_kit::Div {
    div()
        .absolute()
        .left_1()
        .top_3p5()
        .size_1p5()
        .rounded_full()
        .bg(cx.theme().primary)
}

pub(super) fn event_icon(icon: Icon, color: Hsla, _cx: &App) -> AnyElement {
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

pub(super) fn body_preview(id: String, body: &str, expanded: bool, cx: &App) -> AnyElement {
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

pub(super) fn event_title(actor: &str, verb: &str, when: &str, cx: &App) -> AnyElement {
    h_flex()
        .gap_1p5()
        .text_xs()
        .min_w_0()
        .child(
            div()
                .flex_none()
                .font_medium()
                .text_sm()
                .text_color(cx.theme().foreground)
                .child(actor.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(cx.theme().muted_foreground)
                .child(verb.to_string()),
        )
        .child(
            div()
                .flex_none()
                .text_color(cx.theme().muted_foreground)
                .child(when.to_string()),
        )
        .into_any_element()
}

pub(super) fn jump_icon(cx: &App) -> AnyElement {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{at, comment, commit, pull_request, review, thread};

    fn kinds(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                Event::Push { commits, .. } => format!("push {}", commits.len()),
                Event::ForcePush(_) => "force-push".to_string(),
                Event::Review { comments, .. } => format!("review {}", comments.len()),
                Event::Comment(_) => "comment".to_string(),
            })
            .collect()
    }

    #[test]
    fn a_push_ends_where_something_else_happened() {
        let mut pull = pull_request();
        pull.commits = vec![
            commit("a", None, 10),
            commit("b", Some("a"), 20),
            commit("c", Some("b"), 40),
        ];
        pull.comments.push(comment("bob", 30));
        let events = events(&pull, &[]);
        assert_eq!(kinds(&events), ["push 2", "comment", "push 1"]);
        let Event::Push { commits, .. } = &events[2] else {
            panic!("not a push");
        };
        assert_eq!(commits[0].0, 2);
    }

    #[test]
    fn a_review_keeps_its_comments_and_comes_when_it_was_sent() {
        let mut pull = pull_request();
        pull.commits = vec![commit("a", None, 10), commit("b", Some("a"), 25)];
        let mut sent = review("bob", ReviewState::ChangesRequested, "", Some(30));
        sent.id = 7;
        pull.reviews.push(sent);
        // Written before the second commit, sent after it.
        let mut first = comment("bob", 20);
        first.review_id = Some(7);
        let mut second = comment("bob", 22);
        second.review_id = Some(7);
        let threads = vec![
            thread("src/a.rs", Some(1), vec![first]),
            thread("src/b.rs", Some(2), vec![second, comment("alice", 50)]),
        ];
        let events = events(&pull, &threads);
        assert_eq!(kinds(&events), ["push 2", "review 2", "review 1"]);
        assert_eq!(events[1].at(), at(30));
        // The reply came with no review to speak of, and stands alone.
        let reply = events[2].lone_comment().expect("a lone comment");
        assert!(reply.reply);
        assert_eq!(reply.thread_ix, 1);
        assert!(events[1].lone_comment().is_none());
    }

    #[test]
    fn a_review_that_says_nothing_is_left_out() {
        let mut pull = pull_request();
        pull.reviews = vec![
            review("bob", ReviewState::Commented, " ", Some(10)),
            review("bob", ReviewState::Approved, "", Some(20)),
            review("me", ReviewState::Pending, "draft", None),
        ];
        assert_eq!(kinds(&events(&pull, &[])), ["review 0"]);
    }
}
