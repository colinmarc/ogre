use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants as _},
    diff::{DiffAnnotation, DiffLinePosition},
    h_flex,
    input::{Escape as InputEscape, InputEvent, Textarea, TextareaState},
    kbd::Kbd,
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Subscription, WeakEntity, Window, canvas, div, prelude::FluentBuilder as _,
    px,
};
use jiff::Timestamp;

use super::reactions::{reaction_picker, reaction_pills};
use super::review::{Review, ReviewEvent, diff_side};
use crate::format::{absolute, relative};
use crate::model::{
    Comment, CommitRange, DraftComment, Note, NoteLocation, Priority, Side, Thread,
};
use crate::session::Shown;

#[derive(Clone, Debug)]
pub enum EditorTarget {
    New {
        path: String,
        side: Side,
        start_line: Option<u64>,
        line: u64,
        /// The diff on screen, when not the whole pull request's.
        on: Option<CommitRange>,
    },
    Reply {
        thread_node_id: String,
        path: String,
        side: Side,
        line: Option<u64>,
    },
    EditDraft {
        draft_id: i64,
    },
    EditNote {
        note_id: i64,
    },
}

/// What saving an editor's contents does to the pending review, or to a
/// private note.
#[derive(Debug, PartialEq, Eq)]
pub enum Edit {
    Insert(DraftComment),
    Rewrite { draft_id: i64, body: String },
    RewriteNote { note_id: i64, body: String },
}

impl EditorTarget {
    /// The change to make when the editor is saved with `body` in it.
    pub fn save(self, body: String) -> Edit {
        let (path, side, start_line, line, reply_to, on) = match self {
            EditorTarget::New {
                path,
                side,
                start_line,
                line,
                on,
            } => (path, side, start_line, line, None, on),
            EditorTarget::Reply {
                thread_node_id,
                path,
                side,
                line,
            } => (
                path,
                side,
                None,
                line.unwrap_or(1),
                Some(thread_node_id),
                None,
            ),
            EditorTarget::EditDraft { draft_id } => return Edit::Rewrite { draft_id, body },
            EditorTarget::EditNote { note_id } => return Edit::RewriteNote { note_id, body },
        };
        Edit::Insert(DraftComment {
            id: 0,
            path,
            side,
            start_line,
            line,
            body,
            reply_to,
            created_at: Timestamp::now(),
            on,
        })
    }

    /// The private note to keep instead, when the editor is for a new
    /// comment: on the same lines, and the reviewer's own.
    pub fn note(&self, body: String) -> Option<Note> {
        let EditorTarget::New {
            path,
            side,
            start_line,
            line,
            on,
        } = self
        else {
            return None;
        };
        Some(Note {
            id: 0,
            at: NoteLocation {
                path: path.clone(),
                side: *side,
                start_line: *start_line,
                line: *line,
                on: on.clone(),
            },
            body,
            by_agent: false,
            priority: None,
            created_at: Timestamp::now(),
        })
    }
}

pub struct CommentEditor {
    pub textarea: Entity<TextareaState>,
    pub target: EditorTarget,
    _subscription: Subscription,
}

impl CommentEditor {
    pub fn new(
        target: EditorTarget,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Review>,
    ) -> Self {
        let textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 14)
                .placeholder("Leave a comment… (Markdown)")
        });
        textarea.update(cx, |state, cx| {
            if !initial.is_empty() {
                state.set_value(initial, window, cx);
            }
            state.focus(window, cx);
        });
        let subscription = cx.subscribe_in(
            &textarea,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter {
                    secondary: true, ..
                } = event
                {
                    this.save_comment(window, cx);
                }
            },
        );
        Self {
            textarea,
            target,
            _subscription: subscription,
        }
    }
}

/// A thread, pending comment, note or editor among the lines of the diff on
/// screen, with the Markdown drawn in it.
pub(super) struct ShownComment<'a> {
    pub annotation: DiffAnnotation,
    /// Each body's text under the key of its view in [`CommentBodies`], in
    /// the order they are drawn.
    pub bodies: Vec<(String, &'a str)>,
}

/// Everything drawn among the lines of the diff `shown`, in no particular
/// order. A comment open in the editor has no body of its own to show.
pub(super) fn shown_comments<'a>(
    shown: Option<&Shown>,
    threads: &'a [Thread],
    drafts: &'a [DraftComment],
    notes: &'a [Note],
    editing: Option<&EditorTarget>,
) -> Vec<ShownComment<'a>> {
    let mut comments = Vec::new();
    let Some(shown) = shown else {
        return comments;
    };
    let draft_body = |draft: &'a DraftComment| {
        let editing =
            matches!(editing, Some(EditorTarget::EditDraft { draft_id }) if *draft_id == draft.id);
        (!editing).then(|| (format!("draft-{}", draft.id), draft.body.as_str()))
    };
    for thread in threads {
        let id = SharedString::from(thread.node_id.clone());
        let annotation = match shown.thread_line(thread) {
            Some(line) => DiffAnnotation::line(
                id,
                DiffLinePosition::new(thread.path.clone(), diff_side(thread.side), line as usize),
            ),
            None if shown.partial => continue,
            None => DiffAnnotation::file(id, thread.path.clone()),
        };
        let reply = drafts
            .iter()
            .find(|d| d.reply_to.as_deref() == Some(thread.node_id.as_str()));
        let bodies = thread
            .comments
            .iter()
            .map(|comment| (comment.node_id.clone(), comment.body.as_str()))
            .chain(reply.and_then(draft_body))
            .collect();
        comments.push(ShownComment { annotation, bodies });
    }
    for draft in drafts {
        if draft.reply_to.is_some() || !shown.has_draft(draft) {
            continue;
        }
        comments.push(ShownComment {
            annotation: DiffAnnotation::line(
                SharedString::from(format!("draft-{}", draft.id)),
                DiffLinePosition::new(
                    draft.path.clone(),
                    diff_side(draft.side),
                    draft.line as usize,
                ),
            ),
            bodies: draft_body(draft).into_iter().collect(),
        });
    }
    for note in notes {
        let at = &note.at;
        if !shown.has_note(at) {
            continue;
        }
        let editing =
            matches!(editing, Some(EditorTarget::EditNote { note_id }) if *note_id == note.id);
        comments.push(ShownComment {
            annotation: DiffAnnotation::line(
                SharedString::from(format!("note-{}", note.id)),
                DiffLinePosition::new(at.path.clone(), diff_side(at.side), at.line as usize),
            ),
            bodies: (!editing)
                .then(|| (format!("note-{}", note.id), note.body.as_str()))
                .into_iter()
                .collect(),
        });
    }
    if let Some(EditorTarget::New {
        path, side, line, ..
    }) = editing
    {
        comments.push(ShownComment {
            annotation: DiffAnnotation::line(
                EDITOR_ID,
                DiffLinePosition::new(path.clone(), diff_side(*side), *line as usize),
            ),
            bodies: Vec::new(),
        });
    }
    comments
}

/// The Markdown views of the comments shown in the diff, kept by the review
/// and not by the elements that draw them, so that search can read their
/// text, mark what it finds and scroll to it.
#[derive(Default)]
pub struct CommentBodies {
    views: Arc<HashMap<String, Entity<TextViewState>>>,
    bodies: HashMap<String, Body>,
}

struct Body {
    text: String,
    _subscription: Subscription,
}

impl CommentBodies {
    pub(super) fn view(&self, key: &str) -> Option<&Entity<TextViewState>> {
        self.views.get(key)
    }
}

impl Review {
    /// Brings the Markdown views in line with the comments the diff shows,
    /// and returns what to draw them in, and whether any comment came, went
    /// or changed.
    pub(super) fn sync_comments(&mut self, cx: &mut Context<Self>) -> (Vec<DiffAnnotation>, bool) {
        let (threads, drafts, notes) = (
            self.threads.clone(),
            self.drafts.clone(),
            self.notes.clone(),
        );
        let shown = self.shown_commits();
        let comments = shown_comments(
            shown.as_ref(),
            &threads,
            &drafts,
            &notes,
            self.editor.as_ref().map(|editor| &editor.target),
        );
        let mut changed = false;
        let mut kept = HashSet::new();
        for (key, text) in comments.iter().flat_map(|comment| &comment.bodies) {
            kept.insert(key.as_str());
            match self.comment_bodies.bodies.get_mut(key) {
                Some(body) if body.text == *text => {}
                Some(body) => {
                    body.text = text.to_string();
                    if let Some(view) = self.comment_bodies.views.get(key) {
                        view.update(cx, |view, cx| view.set_text(text, cx));
                    }
                    changed = true;
                }
                None => {
                    let view = cx.new(|cx| TextViewState::markdown(text, cx));
                    let subscription =
                        cx.observe(&view, |this, view, cx| this.comment_body_changed(&view, cx));
                    Arc::make_mut(&mut self.comment_bodies.views).insert(key.clone(), view);
                    self.comment_bodies.bodies.insert(
                        key.clone(),
                        Body {
                            text: text.to_string(),
                            _subscription: subscription,
                        },
                    );
                    changed = true;
                }
            }
        }
        if kept.len() < self.comment_bodies.bodies.len() {
            self.comment_bodies
                .bodies
                .retain(|key, _| kept.contains(key.as_str()));
            Arc::make_mut(&mut self.comment_bodies.views)
                .retain(|key, _| kept.contains(key.as_str()));
            changed = true;
        }
        let annotations = comments
            .into_iter()
            .map(|comment| comment.annotation)
            .collect();
        (annotations, changed)
    }
}

/// The threads the diff has on screen, by node id, as of when it was last
/// drawn.
pub type InView = Rc<RefCell<HashSet<String>>>;

/// How much of a tall thread has to be on screen for it to count as there.
const IN_VIEW: Pixels = px(48.);

pub struct AnnotationModel {
    review: WeakEntity<Review>,
    threads: Arc<Vec<Thread>>,
    thread_index: HashMap<String, usize>,
    drafts: Arc<Vec<DraftComment>>,
    notes: Arc<Vec<Note>>,
    bodies: Arc<HashMap<String, Entity<TextViewState>>>,
    editor: Option<(Entity<TextareaState>, EditorTarget)>,
    viewer: String,
    viewer_avatar: Option<String>,
    since: Option<Timestamp>,
    busy: Arc<HashSet<String>>,
    posting: Arc<HashSet<i64>>,
    submitting: bool,
    in_view: InView,
}

const EDITOR_ID: &str = "comment-editor";

impl AnnotationModel {
    pub fn build(review: &Review, cx: &Context<Review>) -> Rc<Self> {
        let thread_index = review
            .threads
            .iter()
            .enumerate()
            .map(|(ix, thread)| (thread.node_id.clone(), ix))
            .collect();
        Rc::new(Self {
            review: cx.entity().downgrade(),
            threads: review.threads.clone(),
            thread_index,
            drafts: review.drafts.clone(),
            notes: review.notes.clone(),
            bodies: review.comment_bodies.views.clone(),
            editor: review
                .editor
                .as_ref()
                .map(|editor| (editor.textarea.clone(), editor.target.clone())),
            viewer: review
                .loaded
                .as_ref()
                .map(|loaded| loaded.pull.viewer.clone())
                .unwrap_or_default(),
            viewer_avatar: review
                .loaded
                .as_ref()
                .and_then(|loaded| loaded.pull.viewer_avatar.clone()),
            since: review
                .loaded
                .as_ref()
                .and_then(|loaded| loaded.visit.previous_opened_at),
            busy: review.busy_threads.clone(),
            posting: review.posting_drafts.clone(),
            submitting: review.submitting,
            in_view: review.threads_in_view.clone(),
        })
    }

    pub fn render(
        &self,
        annotation: &DiffAnnotation,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let id = annotation.id().to_string();
        let (_, file_name) = crate::format::split_path(annotation.path());
        let location = annotation
            .position()
            .map(|p| format!("{file_name}:{}", p.line()))
            .unwrap_or_else(|| file_name.to_string());
        let accent = cx.theme().primary;
        let (content, kind, color) = if id == EDITOR_ID {
            (self.render_editor(None, window, cx), "New comment", accent)
        } else if let Some(draft_id) = id
            .strip_prefix("draft-")
            .and_then(|s| s.parse::<i64>().ok())
        {
            match self.drafts.iter().find(|d| d.id == draft_id) {
                Some(draft) => (
                    self.render_draft(draft, window, cx),
                    if self.posting.contains(&draft_id) || self.submitting {
                        "Posting comment…"
                    } else {
                        "Pending comment"
                    },
                    accent,
                ),
                None => return div().into_any_element(),
            }
        } else if let Some(note_id) = id.strip_prefix("note-").and_then(|s| s.parse::<i64>().ok()) {
            let editing = matches!(
                &self.editor,
                Some((_, EditorTarget::EditNote { note_id: id })) if *id == note_id
            );
            match self.notes.iter().find(|n| n.id == note_id) {
                Some(_) if editing => (
                    self.render_editor(None, window, cx),
                    "Private note",
                    cx.theme().muted_foreground,
                ),
                Some(note) => return self.render_note(note, location, cx),
                None => return div().into_any_element(),
            }
        } else if let Some(&ix) = self.thread_index.get(&id) {
            let thread = &self.threads[ix];
            let kind = if thread.resolved {
                "Resolved thread"
            } else if thread.outdated {
                "Outdated thread"
            } else {
                "Thread"
            };
            let color = if thread.resolved || thread.outdated {
                cx.theme().muted_foreground
            } else {
                cx.theme().info
            };
            (self.render_thread(thread, window, cx), kind, color)
        } else {
            return div().into_any_element();
        };
        let count = self
            .thread_index
            .get(&id)
            .map(|&ix| self.threads[ix].comments.len())
            .unwrap_or(0);
        div()
            .w_full()
            .py_1p5()
            .font_family(cx.theme().font_family.clone())
            .child(
                v_flex()
                    .w_full()
                    .max_w(gpui_kit::rems(64.))
                    .border_y_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().sidebar)
                    .child(
                        h_flex()
                            .h_7()
                            .px_3()
                            .gap_2()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(div().size_1p5().rounded_full().bg(color))
                            .child(
                                div()
                                    .font_medium()
                                    .text_color(cx.theme().foreground)
                                    .child(kind),
                            )
                            .when(count > 1, |this| this.child(format!("{count} comments")))
                            .child(div().flex_1())
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(location),
                            ),
                    )
                    .child(content),
            )
            .into_any_element()
    }

    /// The Markdown of the comment, pending comment or note under `key`.
    fn body(&self, key: &str, text: &str) -> TextView {
        match self.bodies.get(key) {
            Some(view) => TextView::new(view),
            None => TextView::markdown(SharedString::from(format!("md-{key}")), text.to_string()),
        }
        .selectable(true)
    }

    fn is_new(&self, at: Timestamp, author: &str) -> bool {
        self.since.is_some_and(|since| at > since) && author != self.viewer
    }

    fn render_thread(&self, thread: &Thread, window: &mut Window, cx: &mut App) -> AnyElement {
        let node_id = thread.node_id.clone();
        let replying = matches!(
            &self.editor,
            Some((_, EditorTarget::Reply { thread_node_id, .. })) if thread_node_id == &node_id
        );
        let busy = self.busy.contains(&node_id);
        let review = self.review.clone();
        let resolve_review = self.review.clone();
        let resolved = thread.resolved;
        let reply_draft = self
            .drafts
            .iter()
            .find(|d| d.reply_to.as_deref() == Some(node_id.as_str()))
            .cloned();
        let excerpt = thread
            .outdated
            .then(|| thread.comments.first().and_then(|c| c.diff_hunk.clone()))
            .flatten();
        v_flex()
            .w_full()
            .relative()
            // Draws nothing: it is there to say when the thread is on screen.
            .child({
                let (in_view, node_id) = (self.in_view.clone(), node_id.clone());
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let height = bounds.size.height;
                        let shown = bounds.intersect(&window.content_mask().bounds).size;
                        if height > px(0.) && shown.height >= height.min(IN_VIEW) {
                            in_view.borrow_mut().insert(node_id);
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full()
            })
            .when_some(excerpt, |this, hunk| {
                this.child(render_excerpt(&hunk, thread.original_line, cx))
            })
            .children(thread.comments.iter().enumerate().map(|(ix, comment)| {
                let is_new = self.is_new(comment.created_at, &comment.author);
                self.render_comment(
                    &comment.node_id,
                    &comment.author,
                    comment.author_avatar.as_deref(),
                    &comment.body,
                    comment.created_at,
                    is_new,
                    ix > 0,
                    None,
                    Some(comment),
                    window,
                    cx,
                )
            }))
            .when_some(reply_draft, |this, draft| {
                this.child(self.render_draft_inner(&draft, true, window, cx))
            })
            .child(if replying {
                self.render_editor(Some(&node_id), window, cx)
            } else {
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new(SharedString::from(format!("reply-{node_id}")))
                            .ghost()
                            .xsmall()
                            .icon(gpui_kit::assets::IconName::Reply)
                            .label("Reply")
                            .on_click({
                                let node_id = node_id.clone();
                                let thread = thread.clone();
                                move |_, window, cx| {
                                    let target = EditorTarget::Reply {
                                        thread_node_id: node_id.clone(),
                                        path: thread.path.clone(),
                                        side: thread.side,
                                        line: thread.line,
                                    };
                                    let _ = review.update(cx, |this, cx| {
                                        this.open_editor(target, String::new(), window, cx)
                                    });
                                }
                            }),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(SharedString::from(format!("resolve-{node_id}")))
                            .ghost()
                            .xsmall()
                            .icon(if resolved {
                                Icon::new(IconName::Undo)
                            } else {
                                Icon::new(gpui_kit::assets::IconName::Circle)
                            })
                            .label(if resolved { "Unresolve" } else { "Resolve" })
                            .loading(busy)
                            .disabled(busy)
                            .on_click({
                                let node_id = node_id.clone();
                                move |_, _, cx| {
                                    let _ = resolve_review.update(cx, |this, cx| {
                                        this.set_thread_resolved(node_id.clone(), !resolved, cx)
                                    });
                                }
                            }),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_comment(
        &self,
        id: &str,
        author: &str,
        avatar_url: Option<&str>,
        body: &str,
        at: Timestamp,
        is_new: bool,
        divider: bool,
        badge: Option<&'static str>,
        // The comment as GitHub has it, which a pending one isn't yet.
        posted: Option<&Comment>,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        h_flex()
            .w_full()
            .items_start()
            .px_3()
            .py_2p5()
            .gap_2p5()
            .when(divider, |this| {
                this.border_t_1().border_color(cx.theme().border)
            })
            .when(is_new, |this| {
                this.border_l_2().border_color(cx.theme().primary)
            })
            .child(avatar(author, avatar_url, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .child(div().font_medium().text_sm().child(author.to_string()))
                            .child(
                                div()
                                    .id(SharedString::from(format!("when-{id}")))
                                    .text_color(muted)
                                    .tooltip({
                                        let when = absolute(at);
                                        move |window, cx| {
                                            gpui_kit::component::tooltip::Tooltip::new(when.clone())
                                                .build(window, cx)
                                        }
                                    })
                                    .child(format!("{} ago", relative(at))),
                            )
                            .when(is_new, |this| {
                                this.child(
                                    div()
                                        .font_medium()
                                        .text_color(cx.theme().primary)
                                        .child("new"),
                                )
                            })
                            .when_some(badge, |this, badge| {
                                this.child(
                                    div()
                                        .px_1p5()
                                        .rounded_full()
                                        .bg(cx.theme().primary.opacity(0.14))
                                        .text_color(cx.theme().primary)
                                        .font_medium()
                                        .child(badge),
                                )
                            })
                            .when_some(posted, |this, comment| {
                                this.child(div().flex_1()).child(reaction_picker(
                                    &self.review,
                                    comment,
                                    cx,
                                ))
                            }),
                    )
                    .child(div().text_sm().child(self.body(id, body)))
                    .children(posted.and_then(|comment| reaction_pills(&self.review, comment, cx))),
            )
            .into_any_element()
    }

    fn render_draft(&self, draft: &DraftComment, window: &mut Window, cx: &mut App) -> AnyElement {
        self.render_draft_inner(draft, false, window, cx)
    }

    fn render_draft_inner(
        &self,
        draft: &DraftComment,
        in_thread: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let editing = matches!(
            &self.editor,
            Some((_, EditorTarget::EditDraft { draft_id })) if *draft_id == draft.id
        );
        if editing {
            return self.render_editor(None, window, cx);
        }
        let review = self.review.clone();
        let delete_review = self.review.clone();
        let submit_review = self.review.clone();
        let draft_id = draft.id;
        let body = draft.body.clone();
        let posting = self.posting.contains(&draft_id);
        let locked = posting || self.submitting;
        v_flex()
            .w_full()
            .when(in_thread, |this| {
                this.border_t_1().border_color(cx.theme().border)
            })
            .child(self.render_comment(
                &format!("draft-{draft_id}"),
                &self.viewer,
                self.viewer_avatar.as_deref(),
                &draft.body,
                draft.created_at,
                false,
                false,
                Some(if locked { "posting…" } else { "pending" }),
                None,
                window,
                cx,
            ))
            .child(
                h_flex()
                    .px_3()
                    .pb_2()
                    .gap_1()
                    .child(
                        Button::new(SharedString::from(format!("edit-draft-{draft_id}")))
                            .ghost()
                            .xsmall()
                            .icon(gpui_kit::assets::IconName::Pencil)
                            .label("Edit")
                            .disabled(locked)
                            .on_click(move |_, window, cx| {
                                let _ = review.update(cx, |this, cx| {
                                    this.open_editor(
                                        EditorTarget::EditDraft { draft_id },
                                        body.clone(),
                                        window,
                                        cx,
                                    )
                                });
                            }),
                    )
                    .child(
                        Button::new(SharedString::from(format!("delete-draft-{draft_id}")))
                            .ghost()
                            .xsmall()
                            .icon(gpui_kit::assets::IconName::Trash)
                            .label("Delete")
                            .disabled(locked)
                            .on_click(move |_, window, cx| {
                                let _ = delete_review
                                    .update(cx, |this, cx| this.delete_draft(draft_id, window, cx));
                            }),
                    )
                    .child(
                        Button::new(SharedString::from(format!("submit-draft-{draft_id}")))
                            .ghost()
                            .xsmall()
                            .icon(gpui_kit::assets::IconName::Send)
                            .label("Submit now")
                            .loading(posting)
                            .disabled(locked)
                            .on_click(move |_, _, cx| {
                                let _ = submit_review
                                    .update(cx, |this, cx| this.submit_draft(draft_id, cx));
                            }),
                    ),
            )
            .into_any_element()
    }

    /// A private note, kept quieter than a thread or a pending comment: no
    /// frame, avatar or color, and muted text. An agent's says so; the
    /// reviewer's own needs no name.
    fn render_note(&self, note: &Note, location: String, cx: &mut App) -> AnyElement {
        let review = self.review.clone();
        let delete_review = self.review.clone();
        let note_id = note.id;
        let body = note.body.clone();
        let muted = cx.theme().muted_foreground;
        let when = match relative(note.created_at).as_str() {
            "now" => "just now".to_string(),
            ago => format!("{ago} ago"),
        };
        div()
            .w_full()
            .py_1()
            .font_family(cx.theme().font_family.clone())
            .child(
                v_flex()
                    .w_full()
                    .max_w(gpui_kit::rems(64.))
                    .px_3()
                    .py_1()
                    .child(
                        h_flex()
                            .h_5()
                            .gap_1p5()
                            .text_xs()
                            .text_color(muted)
                            .children(priority_dot(note.priority, cx))
                            .child(if note.by_agent {
                                "Private note from an agent"
                            } else {
                                "Private note"
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!("when-note-{note_id}")))
                                    .tooltip({
                                        let at = absolute(note.created_at);
                                        move |window, cx| {
                                            gpui_kit::component::tooltip::Tooltip::new(at.clone())
                                                .build(window, cx)
                                        }
                                    })
                                    .child(format!("· {when}")),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new(SharedString::from(format!("edit-note-{note_id}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::new(gpui_kit::assets::IconName::Pencil)
                                            .text_color(muted),
                                    )
                                    .tooltip("Edit note")
                                    .on_click(move |_, window, cx| {
                                        let _ = review.update(cx, |this, cx| {
                                            this.open_editor(
                                                EditorTarget::EditNote { note_id },
                                                body.clone(),
                                                window,
                                                cx,
                                            )
                                        });
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("delete-note-{note_id}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::new(gpui_kit::assets::IconName::Trash)
                                            .text_color(muted),
                                    )
                                    .tooltip("Delete note")
                                    .on_click(move |_, window, cx| {
                                        let _ = delete_review.update(cx, |this, cx| {
                                            this.delete_note(note_id, window, cx)
                                        });
                                    }),
                            )
                            .child(
                                div()
                                    .pl_1()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(location),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().foreground.opacity(0.7))
                            .child(self.body(&format!("note-{note_id}"), &note.body)),
                    ),
            )
            .into_any_element()
    }

    fn render_editor(
        &self,
        thread: Option<&str>,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let Some((textarea, target)) = &self.editor else {
            return div().into_any_element();
        };
        let review = self.review.clone();
        let cancel_review = self.review.clone();
        let submit_review = self.review.clone();
        let note_review = self.review.clone();
        let is_new = matches!(target, EditorTarget::New { .. });
        let is_note = matches!(target, EditorTarget::EditNote { .. });
        let title = match target {
            EditorTarget::New {
                start_line: Some(start),
                line,
                ..
            } => {
                format!("Comment on lines {start}–{line}")
            }
            EditorTarget::New { line, .. } => format!("Comment on line {line}"),
            EditorTarget::Reply { .. } => "Reply".to_string(),
            EditorTarget::EditDraft { .. } => "Edit pending comment".to_string(),
            EditorTarget::EditNote { .. } => "Edit private note".to_string(),
        };
        // The primary action is the accent color on the same quiet button as
        // Cancel, not a filled one.
        let hover = cx.theme().accent;
        let hover = if cx.theme().mode.is_dark() {
            hover.opacity(0.5)
        } else {
            hover
        };
        let save_style = ButtonCustomVariant::new(cx)
            .foreground(cx.theme().primary)
            .hover(hover)
            .active(hover);
        v_flex()
            .w_full()
            .when(thread.is_some(), |this| {
                this.border_t_1().border_color(cx.theme().border)
            })
            .key_context("OgreComment")
            .on_action({
                let cancel_review = cancel_review.clone();
                move |_: &InputEscape, window, cx| {
                    let _ = cancel_review.update(cx, |this, cx| this.cancel_comment(window, cx));
                }
            })
            .child(
                h_flex()
                    .px_3()
                    .pt_2()
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(title),
            )
            .child(
                div().px_3().py_2().child(
                    Textarea::new(textarea)
                        .small()
                        .rounded(cx.theme().radius * 0.5),
                ),
            )
            .child(
                h_flex()
                    .px_3()
                    .pb_2()
                    .gap_2()
                    .child(
                        Button::new("save-comment")
                            .custom(save_style)
                            .xsmall()
                            .rounded(ButtonRounded::Small)
                            .label(match target {
                                EditorTarget::EditDraft { .. } | EditorTarget::EditNote { .. } => {
                                    "Save"
                                }
                                _ => "Add to review",
                            })
                            .on_click(move |_, window, cx| {
                                let _ = review.update(cx, |this, cx| this.save_comment(window, cx));
                            }),
                    )
                    .when(!is_note, |this| {
                        this.child(
                            Button::new("submit-comment-now")
                                .ghost()
                                .xsmall()
                                .rounded(ButtonRounded::Small)
                                .label("Submit now")
                                .disabled(self.submitting)
                                .on_click(move |_, window, cx| {
                                    let _ = submit_review
                                        .update(cx, |this, cx| this.submit_comment_now(window, cx));
                                }),
                        )
                    })
                    .when(is_new, |this| {
                        this.child(
                            Button::new("save-private-note")
                                .ghost()
                                .xsmall()
                                .rounded(ButtonRounded::Small)
                                .label("Keep as private note")
                                .tooltip("Saved on this machine only, never sent to GitHub")
                                .on_click(move |_, window, cx| {
                                    let _ = note_review
                                        .update(cx, |this, cx| this.save_private_note(window, cx));
                                }),
                        )
                    })
                    .child(
                        Button::new("cancel-comment")
                            .ghost()
                            .xsmall()
                            .rounded(ButtonRounded::Small)
                            .label("Cancel")
                            .on_click(move |_, window, cx| {
                                let _ = cancel_review
                                    .update(cx, |this, cx| this.cancel_comment(window, cx));
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl Review {
    pub fn save_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_editor(window, cx);
    }

    /// Saves what's in the editor and closes it, returning the pending
    /// comment's id if that is what it was. An empty editor stays open.
    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<i64> {
        let editor = self.editor.take()?;
        let body = editor.textarea.read(cx).value().to_string();
        if body.trim().is_empty() {
            self.editor = Some(editor);
            cx.emit(ReviewEvent::Notify("Write something first".into()));
            return None;
        }
        if let EditorTarget::Reply { thread_node_id, .. } = &editor.target {
            // Answering it is as good as reading it.
            self.see_thread(&thread_node_id.clone());
        }
        let mut drafts = (*self.drafts).clone();
        let result = match editor.target.save(body) {
            Edit::Insert(mut draft) => self.store.insert_draft(&self.reference, &draft).map(|id| {
                draft.id = id;
                drafts.push(draft);
                Some(id)
            }),
            Edit::Rewrite { draft_id, body } => {
                self.store.update_draft_body(draft_id, &body).map(|()| {
                    if let Some(draft) = drafts.iter_mut().find(|d| d.id == draft_id) {
                        draft.body = body;
                    }
                    Some(draft_id)
                })
            }
            Edit::RewriteNote { note_id, body } => {
                self.store.update_note_body(note_id, &body).map(|()| {
                    let notes = Arc::make_mut(&mut self.notes);
                    if let Some(note) = notes.iter_mut().find(|n| n.id == note_id) {
                        note.body = body;
                    }
                    None
                })
            }
        };
        let saved = match result {
            Ok(id) => {
                self.drafts = Arc::new(drafts);
                id
            }
            Err(error) => {
                cx.emit(ReviewEvent::Notify(format!(
                    "Couldn't save comment: {error}"
                )));
                None
            }
        };
        self.focus_diff(window, cx);
        cx.notify();
        saved
    }

    /// Keeps what's in a new comment's editor as a private note on the same
    /// lines, and closes it. Nothing is added to the pending review.
    pub fn save_private_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else {
            return;
        };
        let body = editor.textarea.read(cx).value().to_string();
        if body.trim().is_empty() {
            cx.emit(ReviewEvent::Notify("Write something first".into()));
            return;
        }
        let Some(mut note) = editor.target.note(body) else {
            return;
        };
        match self.store.insert_note(&self.reference, &note) {
            Ok(id) => {
                note.id = id;
                Arc::make_mut(&mut self.notes).push(note);
                self.editor = None;
            }
            Err(error) => cx.emit(ReviewEvent::Notify(format!("Couldn't save note: {error}"))),
        }
        self.focus_diff(window, cx);
        cx.notify();
    }

    pub fn delete_note(&mut self, note_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.store.delete_note(&self.reference, note_id) {
            cx.emit(ReviewEvent::Notify(format!(
                "Couldn't delete note: {error}"
            )));
            return;
        }
        Arc::make_mut(&mut self.notes).retain(|n| n.id != note_id);
        if matches!(&self.editor, Some(editor) if matches!(editor.target, EditorTarget::EditNote { note_id: id } if id == note_id))
        {
            self.editor = None;
        }
        self.focus_diff(window, cx);
        cx.notify();
    }

    /// Posts what's in the editor right away, without the rest of the
    /// pending review. It is saved as a pending comment first, so it is
    /// still there if GitHub turns it down.
    pub fn submit_comment_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft_id) = self.save_editor(window, cx) {
            self.submit_draft(draft_id, cx);
        }
    }

    /// Posts one pending comment right away, leaving the others pending.
    pub fn submit_draft(&mut self, draft_id: i64, cx: &mut Context<Self>) {
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        if self.submitting || self.posting_drafts.contains(&draft_id) {
            return;
        }
        let Some(draft) = self.drafts.iter().find(|d| d.id == draft_id).cloned() else {
            return;
        };
        Arc::make_mut(&mut self.posting_drafts).insert(draft_id);
        cx.notify();
        let client = self.client.clone();
        let store = self.store.clone();
        self.in_background(
            cx,
            move || crate::session::submit_comment(&client, &store, &loaded, &draft),
            move |this, result, cx| match result {
                Ok(_) => this.refresh_after_posting([draft_id], cx),
                Err(error) => {
                    Arc::make_mut(&mut this.posting_drafts).remove(&draft_id);
                    cx.emit(ReviewEvent::Notify(format!(
                        "Couldn't post comment: {error:#}"
                    )));
                }
            },
        )
        .detach();
    }

    pub fn delete_draft(&mut self, draft_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.store.delete_draft(draft_id) {
            cx.emit(ReviewEvent::Notify(format!(
                "Couldn't delete comment: {error}"
            )));
            return;
        }
        let drafts: Vec<DraftComment> = self
            .drafts
            .iter()
            .filter(|d| d.id != draft_id)
            .cloned()
            .collect();
        self.drafts = Arc::new(drafts);
        if matches!(&self.editor, Some(editor) if matches!(editor.target, EditorTarget::EditDraft { draft_id: id } if id == draft_id))
        {
            self.editor = None;
        }
        self.focus_diff(window, cx);
        cx.notify();
    }

    pub fn set_thread_resolved(&mut self, node_id: String, resolved: bool, cx: &mut Context<Self>) {
        Arc::make_mut(&mut self.busy_threads).insert(node_id.clone());
        self.see_thread(&node_id);
        cx.notify();
        let client = self.client.clone();
        let thread = node_id.clone();
        self.in_background(
            cx,
            move || client.set_thread_resolved(&thread, resolved),
            move |this, result, cx| {
                Arc::make_mut(&mut this.busy_threads).remove(&node_id);
                match result {
                    Ok(()) => {
                        let threads = Arc::make_mut(&mut this.threads);
                        if let Some(thread) = threads.iter_mut().find(|t| t.node_id == node_id) {
                            thread.resolved = resolved;
                        }
                    }
                    Err(error) => cx.emit(ReviewEvent::Notify(format!(
                        "Couldn't update thread: {error}"
                    ))),
                }
            },
        )
        .detach();
    }
}

fn render_excerpt(hunk: &str, original_line: Option<u64>, cx: &App) -> AnyElement {
    let lines: Vec<&str> = hunk
        .lines()
        .filter(|line| !line.starts_with("@@"))
        .collect();
    let shown = &lines[lines.len().saturating_sub(5)..];
    let muted = cx.theme().muted_foreground;
    v_flex()
        .w_full()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .px_3()
                .pt_1p5()
                .gap_1()
                .text_xs()
                .text_color(muted)
                .child("Code at the time of the comment")
                .when_some(original_line, |this, line| {
                    this.child(format!("· line {line}"))
                }),
        )
        .child(
            v_flex()
                .px_3()
                .py_1p5()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .children(shown.iter().map(|line| {
                    let (marker, rest) = line.split_at(line.len().min(1));
                    let (color, bg) = match marker {
                        "+" => (cx.theme().success, Some(cx.theme().success.opacity(0.1))),
                        "-" => (cx.theme().danger, Some(cx.theme().danger.opacity(0.1))),
                        _ => (muted, None),
                    };
                    h_flex()
                        .w_full()
                        .px_1()
                        .when_some(bg, |this, bg| this.bg(bg))
                        .child(
                            div()
                                .w_3()
                                .flex_none()
                                .text_color(color)
                                .child(marker.to_string()),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(cx.theme().foreground.opacity(0.8))
                                .child(rest.to_string()),
                        )
                })),
        )
        .into_any_element()
}

pub fn avatar(login: &str, url: Option<&str>, cx: &App) -> AnyElement {
    let (initial, color) = avatar_style(login, cx);
    match url {
        Some(url) => {
            let fallback = {
                let initial = initial.clone();
                move || initials_avatar(initial.clone(), color)
            };
            gpui_kit::img(SharedString::from(url.to_string()))
                .flex_none()
                .size_5()
                .mt_0p5()
                .rounded_full()
                .object_fit(gpui_kit::ObjectFit::Cover)
                .with_fallback(fallback.clone())
                .with_loading(fallback)
                .into_any_element()
        }
        None => initials_avatar(initial, color),
    }
}

fn avatar_style(login: &str, cx: &App) -> (String, gpui_kit::Hsla) {
    let palette = [
        cx.theme().info,
        cx.theme().success,
        cx.theme().warning,
        cx.theme().danger,
        cx.theme().primary,
        cx.theme().muted_foreground,
    ];
    let hash = login
        .bytes()
        .fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));
    let color = palette[(hash % palette.len() as u32) as usize];
    let initial = login
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_default();
    (initial, color)
}

fn initials_avatar(initial: String, color: gpui_kit::Hsla) -> AnyElement {
    div()
        .flex_none()
        .size_5()
        .mt_0p5()
        .rounded_full()
        .bg(color.opacity(0.22))
        .text_color(color)
        .text_xs()
        .font_semibold()
        .flex()
        .items_center()
        .justify_center()
        .child(initial)
        .into_any_element()
}

/// A keystroke spelled the way the platform shows it (`⌘↩`), for the tooltip
/// of a button whose shortcut isn't bound to an action.
pub fn shortcut_hint(stroke: &'static str) -> String {
    Kbd::format(&gpui_kit::Keystroke::parse(stroke).expect("valid keystroke"))
}

/// The dot beside a note with a priority: red for P1, yellow for the rest.
pub(super) fn priority_dot(priority: Option<Priority>, cx: &App) -> Option<gpui_kit::Div> {
    let color = match priority? {
        Priority::P1 => cx.theme().danger,
        Priority::P2 | Priority::P3 => cx.theme().warning,
    };
    Some(div().flex_none().size_1p5().rounded_full().bg(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_comment_becomes_a_draft_on_its_lines() {
        let target = EditorTarget::New {
            path: "src/lib.rs".into(),
            side: Side::Left,
            start_line: Some(3),
            line: 5,
            on: Some(CommitRange {
                from: "a".into(),
                to: "b".into(),
            }),
        };
        let Edit::Insert(draft) = target.save("nit".into()) else {
            panic!("expected a new draft");
        };
        assert_eq!(draft.on.as_ref().map(|on| on.to.as_str()), Some("b"));
        assert_eq!(
            (draft.path.as_str(), draft.side),
            ("src/lib.rs", Side::Left)
        );
        assert_eq!((draft.start_line, draft.line), (Some(3), 5));
        assert_eq!((draft.body.as_str(), draft.reply_to), ("nit", None));
    }

    #[test]
    fn a_reply_becomes_a_draft_on_its_thread() {
        let reply = |line| EditorTarget::Reply {
            thread_node_id: "thread-1".into(),
            path: "src/lib.rs".into(),
            side: Side::Right,
            line,
        };
        let Edit::Insert(draft) = reply(Some(9)).save("agreed".into()) else {
            panic!("expected a new draft");
        };
        assert_eq!(draft.reply_to.as_deref(), Some("thread-1"));
        assert_eq!((draft.start_line, draft.line), (None, 9));
        let Edit::Insert(outdated) = reply(None).save("agreed".into()) else {
            panic!("expected a new draft");
        };
        assert_eq!(outdated.line, 1);
    }

    #[test]
    fn a_new_comment_can_be_kept_as_a_note_on_its_lines() {
        let target = EditorTarget::New {
            path: "src/lib.rs".into(),
            side: Side::Left,
            start_line: Some(3),
            line: 5,
            on: None,
        };
        let note = target.note("hmm".into()).unwrap();
        let at = note.at;
        assert_eq!((at.path.as_str(), at.side), ("src/lib.rs", Side::Left));
        assert_eq!((at.start_line, at.line), (Some(3), 5));
        assert_eq!((note.body.as_str(), note.by_agent), ("hmm", false));
        // A reply or an edit has nowhere of its own to keep a note.
        assert!(
            EditorTarget::EditDraft { draft_id: 7 }
                .note("x".into())
                .is_none()
        );
        assert_eq!(
            EditorTarget::EditNote { note_id: 7 }.save("better".into()),
            Edit::RewriteNote {
                note_id: 7,
                body: "better".into()
            }
        );
    }

    #[test]
    fn editing_a_draft_rewrites_its_body() {
        assert_eq!(
            EditorTarget::EditDraft { draft_id: 7 }.save("better".into()),
            Edit::Rewrite {
                draft_id: 7,
                body: "better".into()
            }
        );
    }
}
