use std::collections::HashMap;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use jiff::Timestamp;

use super::activity::{List, RowKey, empty_message, event_icon, jump_icon, plain};
use super::comments::avatar;
use super::review::{Review, ReviewEvent};
use crate::format::{count, preview, relative, split_path};
use crate::model::{ChangedFile, Comment, DraftComment, Note, Review as PullReview, Seen, Thread};

/// Something written on a file's lines.
enum Entry<'a> {
    Thread(usize, &'a Thread),
    Draft(&'a DraftComment),
    Note(&'a Note),
}

impl Entry<'_> {
    /// Where it comes among the others in its file: down the diff, with
    /// threads whose lines are gone at the end.
    fn order(&self) -> (bool, u64) {
        match self {
            Entry::Thread(_, thread) => match thread.line {
                Some(line) => (false, line),
                None => (true, thread.original_line.unwrap_or(0)),
            },
            Entry::Draft(draft) => (false, draft.line),
            Entry::Note(note) => (false, note.at.line),
        }
    }
}

impl Entry<'_> {
    fn key(&self) -> RowKey {
        match self {
            Entry::Thread(ix, _) => RowKey::Thread(*ix),
            Entry::Draft(draft) => RowKey::Draft(draft.id),
            Entry::Note(note) => RowKey::Note(note.id),
        }
    }
}

/// Which of what has been written the list shows.
struct Filter {
    show_resolved: bool,
    only_new: bool,
    since: Option<Timestamp>,
    viewer: String,
}

impl Filter {
    /// Whether someone else wrote this since the last visit.
    fn is_new(&self, at: Timestamp, actor: &str) -> bool {
        self.since.is_some_and(|since| at > since) && actor != self.viewer
    }

    fn thread_is_new(&self, thread: &Thread) -> bool {
        let mut comments = thread.comments.iter();
        comments.any(|c| self.is_new(c.created_at, &c.author))
    }

    fn keeps(&self, entry: &Entry) -> bool {
        match entry {
            Entry::Thread(_, thread) => {
                !thread.comments.is_empty()
                    && (self.show_resolved || !thread.resolved)
                    && (!self.only_new || self.thread_is_new(thread))
            }
            // The reviewer's own, which are never news to them.
            Entry::Draft(_) | Entry::Note(_) => !self.only_new,
        }
    }
}

/// What is written on the files' lines: file by file in the order of the
/// diff, then any files that are no longer in it, and down each file line
/// by line.
fn by_file<'a>(
    files: &'a [ChangedFile],
    threads: &'a [Thread],
    drafts: &'a [DraftComment],
    notes: &'a [Note],
    filter: &Filter,
) -> Vec<(&'a str, Vec<Entry<'a>>)> {
    let threads = threads.iter().enumerate();
    let threads = threads.map(|(ix, thread)| (thread.path.as_str(), Entry::Thread(ix, thread)));
    // A pending reply is shown with the thread it answers.
    let drafts = drafts.iter().filter(|d| d.reply_to.is_none());
    let drafts = drafts.map(|draft| (draft.path.as_str(), Entry::Draft(draft)));
    let notes = notes
        .iter()
        .map(|note| (note.at.path.as_str(), Entry::Note(note)));
    let mut by_path: HashMap<&str, Vec<Entry>> = HashMap::new();
    for (path, entry) in threads.chain(drafts).chain(notes) {
        if filter.keeps(&entry) {
            by_path.entry(path).or_default().push(entry);
        }
    }
    let mut paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    paths.retain(|path| by_path.contains_key(path));
    let mut gone: Vec<&str> = by_path.keys().copied().collect();
    gone.retain(|path| !paths.contains(path));
    gone.sort();
    paths.extend(gone);
    paths
        .into_iter()
        .filter_map(|path| {
            let mut entries = by_path.remove(path)?;
            entries.sort_by_key(Entry::order);
            Some((path, entries))
        })
        .collect()
}

/// Something written about the pull request as a whole.
enum General<'a> {
    Review(&'a PullReview, Timestamp),
    Comment(&'a Comment),
}

impl General<'_> {
    fn at(&self) -> Timestamp {
        match self {
            General::Review(_, at) => *at,
            General::Comment(comment) => comment.created_at,
        }
    }
}

impl Review {
    /// How many threads are still to be dealt with.
    pub fn open_threads(&self) -> usize {
        let open = |t: &&Thread| !t.resolved && !t.comments.is_empty();
        self.threads.iter().filter(open).count()
    }

    /// How many comments someone else has written since the last visit
    /// that the reviewer has yet to go to.
    pub fn new_comments(&self) -> usize {
        let Some(loaded) = &self.loaded else {
            return 0;
        };
        let filter = self.comment_filter();
        let threads = self.threads.iter().flat_map(|t| t.comments.iter());
        let comments = threads
            .chain(loaded.pull.comments.iter())
            .filter(|c| filter.is_new(c.created_at, &c.author) && self.unseen_comment(c))
            .count();
        let reviews = loaded.pull.reviews.iter().filter(|review| {
            !review.body.trim().is_empty()
                && review
                    .submitted_at
                    .is_some_and(|at| filter.is_new(at, &review.author))
                && self.unseen(&Seen::Review(review.id))
        });
        comments + reviews.count()
    }

    /// Whether anything at all has happened since the last visit.
    pub fn has_news(&self) -> bool {
        let loaded = self.loaded.as_ref();
        loaded.is_some_and(|loaded| !loaded.whats_new().is_empty())
    }

    fn toggle_resolved(&mut self, cx: &mut Context<Self>) {
        self.show_resolved = !self.show_resolved;
        cx.notify();
    }

    fn toggle_only_new(&mut self, cx: &mut Context<Self>) {
        self.only_new = !self.only_new;
        cx.notify();
    }

    fn comment_filter(&self) -> Filter {
        let loaded = self.loaded.as_ref();
        Filter {
            show_resolved: self.show_resolved,
            only_new: self.only_new,
            since: loaded.and_then(|loaded| loaded.visit.previous_opened_at),
            viewer: loaded.map(|l| l.pull.viewer.clone()).unwrap_or_default(),
        }
    }

    /// Goes to the next or the previous thing written on the diff, in the
    /// order the list of comments has them, and around from the end to the
    /// start. While a commit or some other part of the pull request is
    /// shown, it keeps to the threads on those lines.
    pub fn step_comment(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown.is_some() {
            return self.move_thread(direction, cx);
        }
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        let (threads, drafts, notes) = (
            self.threads.clone(),
            self.drafts.clone(),
            self.notes.clone(),
        );
        let filter = self.comment_filter();
        let keys: Vec<RowKey> = by_file(&loaded.files, &threads, &drafts, &notes, &filter)
            .into_iter()
            .flat_map(|(_, entries)| entries)
            .map(|entry| entry.key())
            .collect();
        if keys.is_empty() {
            cx.emit(ReviewEvent::Status("No comments on the diff".into()));
            return;
        }
        let cursor = self.comment_list.cursor.as_ref();
        let current = cursor.and_then(|cursor| keys.iter().position(|key| key == cursor));
        let next = match current {
            Some(ix) => (ix as isize + direction).rem_euclid(keys.len() as isize) as usize,
            None if direction < 0 => keys.len() - 1,
            None => 0,
        };
        self.comment_list.cursor = Some(keys[next].clone());
        self.see_row(&keys[next]);
        self.comment_list_follow = true;
        match keys[next] {
            RowKey::Thread(ix) => self.jump_to_thread(ix, cx),
            RowKey::Draft(id) => self.jump_to_draft(id, window, cx),
            RowKey::Note(id) => self.jump_to_note(id, window, cx),
            _ => {}
        }
        cx.notify();
    }

    /// Everything anyone has written, to go through one at a time: file by
    /// file and line by line in the order of the diff, and after that what
    /// was said about the pull request as a whole.
    pub fn render_comment_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(loaded) = self.loaded.clone() else {
            return div().into_any_element();
        };
        let (threads, drafts, notes) = (
            self.threads.clone(),
            self.drafts.clone(),
            self.notes.clone(),
        );
        let filter = self.comment_filter();
        let is_new = |at: Timestamp, actor: &str| filter.is_new(at, actor);
        let muted = cx.theme().muted_foreground;
        let (show_resolved, only_new) = (self.show_resolved, self.only_new);
        let fresh_threads = threads.iter().filter(|t| filter.thread_is_new(t)).count();
        let resolved = threads
            .iter()
            .filter(|t| t.resolved && !t.comments.is_empty())
            .count();
        let open = self.open_threads();

        let mut general: Vec<General> = Vec::new();
        general.extend(loaded.pull.comments.iter().map(General::Comment));
        general.extend(loaded.pull.reviews.iter().filter_map(|review| {
            let at = review.submitted_at?;
            (!review.body.trim().is_empty()).then_some(General::Review(review, at))
        }));
        if only_new {
            general.retain(|item| match item {
                General::Review(review, at) => is_new(*at, &review.author),
                General::Comment(comment) => is_new(comment.created_at, &comment.author),
            });
        }
        general.sort_by_key(General::at);

        let files = by_file(&loaded.files, &threads, &drafts, &notes, &filter);

        let mut rows: Vec<(Option<RowKey>, AnyElement)> = Vec::new();
        for (path, entries) in files {
            rows.push(plain(file_header(path, entries.len(), cx)));
            for entry in entries {
                rows.push(match entry {
                    Entry::Thread(ix, thread) => {
                        let mut comments = thread.comments.iter();
                        let fresh = comments
                            .any(|c| is_new(c.created_at, &c.author) && self.unseen_comment(c));
                        let pending = drafts
                            .iter()
                            .any(|d| d.reply_to.as_deref() == Some(thread.node_id.as_str()));
                        (
                            Some(RowKey::Thread(ix)),
                            self.render_thread_row(ix, thread, fresh, pending, window, cx),
                        )
                    }
                    Entry::Draft(draft) => (
                        Some(RowKey::Draft(draft.id)),
                        self.render_draft_row(draft, window, cx),
                    ),
                    Entry::Note(note) => (
                        Some(RowKey::Note(note.id)),
                        self.render_note_row(note, window, cx),
                    ),
                });
            }
        }
        if !general.is_empty() {
            rows.push(plain(conversation_header(general.len(), cx)));
        }
        for item in general {
            rows.push(match item {
                General::Review(review, at) => self.render_review(
                    List::Comments,
                    review.id,
                    &review.author,
                    review.state,
                    &review.body,
                    0,
                    at,
                    is_new(at, &review.author) && self.unseen(&Seen::Review(review.id)),
                    window,
                    cx,
                ),
                General::Comment(comment) => {
                    let fresh =
                        is_new(comment.created_at, &comment.author) && self.unseen_comment(comment);
                    self.render_pull_comment(List::Comments, comment, fresh, window, cx)
                }
            });
        }
        if rows.is_empty() {
            rows.push(plain(empty_message(
                match (only_new, resolved > 0) {
                    (true, _) => "Nothing new since your last visit",
                    (false, true) => "Nothing unresolved",
                    (false, false) => "No comments yet",
                },
                cx,
            )));
        }

        let pending = drafts.len();
        let header = h_flex()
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
                    .child(format!("{open} open")),
            )
            .when(pending > 0, |this| this.child(format!("{pending} pending")))
            .child(div().flex_1())
            .when(only_new || fresh_threads > 0, |this| {
                this.child(
                    Button::new("comments-toggle-new")
                        .ghost()
                        .xsmall()
                        .label(if only_new {
                            "Show all".to_string()
                        } else {
                            format!("Only {fresh_threads} new")
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_only_new(cx))),
                )
            })
            .when(resolved > 0, |this| {
                this.child(
                    Button::new("comments-toggle-resolved")
                        .ghost()
                        .xsmall()
                        .label(if show_resolved {
                            "Hide resolved".to_string()
                        } else {
                            format!("{resolved} resolved")
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_resolved(cx))),
                )
            });
        let list = self.render_list(List::Comments, rows, cx);
        // Keeps up with the thread the diff has moved to.
        if std::mem::take(&mut self.comment_list_follow) {
            self.comment_list.reveal_cursor();
        }
        v_flex()
            .size_full()
            .min_h_0()
            .child(header)
            .child(list)
            .into_any_element()
    }

    fn render_thread_row(
        &self,
        ix: usize,
        thread: &Thread,
        fresh: bool,
        pending_reply: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some(first) = thread.comments.first() else {
            return div().into_any_element();
        };
        let last = thread.comments.last().unwrap_or(first);
        let replies = thread.comments.len() - 1;
        let location = match thread.line {
            Some(line) => format!("line {line}"),
            None => "outdated".to_string(),
        };
        self.row(
            List::Comments,
            RowKey::Thread(ix),
            SharedString::from(format!("thread-{}", thread.node_id)),
            self.thread_cursor == Some(ix),
            fresh,
            window,
            cx,
        )
        .when(thread.resolved, |this| this.opacity(0.6))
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
                        .text_color(muted)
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
                                .truncate()
                                .min_w_0()
                                .child(location),
                        )
                        .when(thread.resolved, |this| this.child("resolved"))
                        .child(div().flex_1())
                        .child(div().flex_none().child(relative(last.created_at))),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().foreground.opacity(0.85))
                        .child(preview(&first.body, 140)),
                )
                // The latest reply says where the thread has got to.
                .when(replies > 0, |this| {
                    this.child(div().text_xs().text_color(muted).child(match replies {
                        1 => format!("↳ {}: {}", last.author, preview(&last.body, 100)),
                        n => format!(
                            "↳ {n} replies, last from {}: {}",
                            last.author,
                            preview(&last.body, 100)
                        ),
                    }))
                })
                .when(pending_reply, |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child("your reply is pending"),
                    )
                }),
        )
        .child({
            let node_id = thread.node_id.clone();
            let resolve = !thread.resolved;
            Button::new(SharedString::from(format!("resolve-{node_id}")))
                .ghost()
                .xsmall()
                // A check says the thread is resolved, so an open one gets an
                // empty circle to fill in.
                .icon(if thread.resolved {
                    Icon::new(IconName::CircleCheck)
                } else {
                    Icon::new(gpui_kit::assets::IconName::Circle)
                })
                .disabled(self.busy_threads.contains(&node_id))
                .tooltip(if resolve {
                    "Resolve thread"
                } else {
                    "Unresolve thread"
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.set_thread_resolved(node_id.clone(), resolve, cx)
                }))
        })
        .on_click(cx.listener(move |this, _, _, cx| this.jump_to_thread(ix, cx)))
        .into_any_element()
    }

    /// A comment of the reviewer's own that hasn't been sent yet.
    fn render_draft_row(
        &self,
        draft: &DraftComment,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let draft_id = draft.id;
        self.row(
            List::Comments,
            RowKey::Draft(draft_id),
            SharedString::from(format!("pending-comment-{draft_id}")),
            false,
            false,
            window,
            cx,
        )
        .child(event_icon(
            Icon::new(gpui_kit::assets::IconName::MessageSquarePlus),
            cx.theme().warning,
            cx,
        ))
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
                        .child(div().text_color(cx.theme().warning).child("pending"))
                        .child(
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(format!("line {}", draft.line)),
                        )
                        .child(div().flex_1())
                        .child(div().flex_none().child(relative(draft.created_at))),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().foreground.opacity(0.85))
                        .child(preview(&draft.body, 140)),
                ),
        )
        .child(jump_icon(cx))
        .on_click(cx.listener(move |this, _, window, cx| this.jump_to_draft(draft_id, window, cx)))
        .into_any_element()
    }
}

/// The heading over what is written on one file. A band and not a row: there
/// is nothing to click, so it takes no hover and no pointer.
fn file_header(path: &str, entries: usize, cx: &Context<Review>) -> AnyElement {
    let (directory, name) = split_path(path);
    let faint = cx.theme().muted_foreground.opacity(0.7);
    group_header(cx)
        .font_family(cx.theme().mono_font_family.clone())
        .child(
            div()
                .flex_none()
                .font_medium()
                .text_color(cx.theme().foreground)
                .child(name.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(faint)
                .child(directory.to_string()),
        )
        .child(
            div()
                .flex_none()
                .text_color(faint)
                .child(count(entries, "comment")),
        )
        .into_any_element()
}

/// The heading over the comments that are on no file.
fn conversation_header(entries: usize, cx: &Context<Review>) -> AnyElement {
    group_header(cx)
        .child(
            div()
                .flex_1()
                .font_medium()
                .text_color(cx.theme().foreground)
                .child("Conversation"),
        )
        .child(
            div()
                .flex_none()
                .text_color(cx.theme().muted_foreground.opacity(0.7))
                .child(count(entries, "comment")),
        )
        .into_any_element()
}

/// The tinted band that sets one group of comments off from the last.
fn group_header(cx: &Context<Review>) -> gpui_kit::Div {
    h_flex()
        .w_full()
        .flex_none()
        .h_7()
        .px_3()
        .gap_1p5()
        .text_xs()
        .bg(cx.theme().foreground.opacity(0.06))
        .border_b_1()
        .border_color(cx.theme().sidebar_border)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FileStatus;
    use crate::testing::{at, comment, file, thread};

    fn filter(show_resolved: bool, only_new: bool) -> Filter {
        Filter {
            show_resolved,
            only_new,
            since: Some(at(100)),
            viewer: "me".into(),
        }
    }

    fn lines(files: &[(&str, Vec<Entry>)]) -> Vec<(String, Vec<Option<u64>>)> {
        let line = |entry: &Entry| match entry {
            Entry::Thread(_, thread) => thread.line,
            _ => None,
        };
        files
            .iter()
            .map(|(path, entries)| (path.to_string(), entries.iter().map(line).collect()))
            .collect()
    }

    #[test]
    fn comments_follow_the_diff_with_outdated_threads_last_in_their_file() {
        let files = [
            file("src/b.rs", FileStatus::Modified),
            file("src/a.rs", FileStatus::Modified),
        ];
        let mut resolved = thread("src/b.rs", Some(1), vec![comment("bob", 10)]);
        resolved.resolved = true;
        let threads = [
            thread("src/a.rs", Some(30), vec![comment("bob", 10)]),
            thread("src/b.rs", None, vec![comment("bob", 10)]),
            thread("src/b.rs", Some(20), vec![comment("bob", 10)]),
            thread("gone.rs", Some(5), vec![comment("bob", 10)]),
            thread("src/a.rs", Some(3), vec![comment("bob", 10)]),
            resolved,
        ];
        let open = by_file(&files, &threads, &[], &[], &filter(false, false));
        assert_eq!(
            lines(&open),
            [
                ("src/b.rs".to_string(), vec![Some(20), None]),
                ("src/a.rs".to_string(), vec![Some(3), Some(30)]),
                ("gone.rs".to_string(), vec![Some(5)]),
            ]
        );
        let all = by_file(&files, &threads, &[], &[], &filter(true, false));
        assert_eq!(lines(&all)[0].1, [Some(1), Some(20), None]);
    }

    #[test]
    fn only_new_keeps_threads_someone_else_wrote_on_since_the_last_visit() {
        let files = [file("src/a.rs", FileStatus::Modified)];
        let threads = [
            thread("src/a.rs", Some(1), vec![comment("bob", 10)]),
            thread(
                "src/a.rs",
                Some(2),
                vec![comment("bob", 10), comment("me", 150)],
            ),
            thread(
                "src/a.rs",
                Some(3),
                vec![comment("me", 10), comment("bob", 150)],
            ),
        ];
        let new = by_file(&files, &threads, &[], &[], &filter(false, true));
        assert_eq!(lines(&new), [("src/a.rs".to_string(), vec![Some(3)])]);
    }
}
