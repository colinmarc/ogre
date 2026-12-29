use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Textarea, TextareaState},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, WeakEntity, Window, div, prelude::FluentBuilder as _,
};

use super::review::{Review, ReviewEvent};
use crate::format::{short_sha, split_path};
use crate::model::{DraftComment, ReviewVerdict};
use crate::session;
use crate::store::DraftReview;

pub struct SubmitDialog {
    review: WeakEntity<Review>,
    body: Entity<TextareaState>,
    verdict: ReviewVerdict,
    drafts: Arc<Vec<DraftComment>>,
    own_pull: bool,
    submitting: bool,
    open: bool,
    error: Option<String>,
}

impl SubmitDialog {
    fn verdict_button(
        &self,
        id: &'static str,
        verdict: ReviewVerdict,
        label: &'static str,
        icon: Icon,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.verdict == verdict;
        let disabled = self.own_pull && verdict != ReviewVerdict::Comment;
        Button::new(id)
            .small()
            .icon(icon)
            .label(label)
            .map(|this| {
                if selected {
                    this.primary()
                } else {
                    this.outline()
                }
            })
            .disabled(disabled || self.submitting)
            .when(disabled, |this| {
                this.tooltip("You can't approve or request changes on your own pull request")
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.verdict == verdict {
                    return;
                }
                this.choose(verdict, window, cx)
            }))
            .into_any_element()
    }

    fn choose(&mut self, verdict: ReviewVerdict, window: &mut Window, cx: &mut Context<Self>) {
        if self.own_pull && verdict != ReviewVerdict::Comment {
            self.error =
                Some("You can't approve or request changes on your own pull request.".into());
            cx.notify();
            return;
        }
        if self.verdict == verdict {
            self.submit(window, cx);
        } else {
            self.verdict = verdict;
            self.error = None;
            cx.notify();
        }
    }

    pub fn closed(&mut self) {
        self.open = false;
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting {
            return;
        }
        let body = self.body.read(cx).value().to_string();
        if self.drafts.is_empty()
            && body.trim().is_empty()
            && self.verdict != ReviewVerdict::Approve
        {
            self.error = Some("Add a comment or a summary before submitting.".into());
            cx.notify();
            return;
        }
        // A pending comment being posted on its own, or just posted, mustn't
        // go out a second time with the rest.
        let posting = self
            .review
            .read_with(cx, |review, _| !review.posting_drafts.is_empty())
            .unwrap_or(false);
        if posting {
            self.error =
                Some("A comment is still on its way to GitHub. Try again in a moment.".into());
            cx.notify();
            return;
        }
        self.submitting = true;
        self.error = None;
        cx.notify();
        let verdict = self.verdict;
        let review = self.review.clone();
        let _ = review.update(cx, |review, cx| {
            review.submit(verdict, body, window, cx);
        });
    }

    pub fn finished(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.submitting = false;
        self.error = error;
        cx.notify();
    }
}

impl Render for SubmitDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let pending = self.drafts.len();
        v_flex()
            .key_context("OgreSubmit")
            .on_action(cx.listener(|this, _: &super::SubmitApprove, window, cx| {
                this.choose(ReviewVerdict::Approve, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &super::SubmitRequestChanges, window, cx| {
                    this.choose(ReviewVerdict::RequestChanges, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &super::SubmitReview, window, cx| {
                this.choose(ReviewVerdict::Comment, window, cx)
            }))
            .gap_3()
            .w_full()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.verdict_button(
                        "verdict-comment",
                        ReviewVerdict::Comment,
                        "Comment",
                        Icon::new(gpui_kit::assets::IconName::MessageSquare),
                        cx,
                    ))
                    .child(self.verdict_button(
                        "verdict-approve",
                        ReviewVerdict::Approve,
                        "Approve",
                        Icon::new(IconName::CircleCheck),
                        cx,
                    ))
                    .child(self.verdict_button(
                        "verdict-changes",
                        ReviewVerdict::RequestChanges,
                        "Request changes",
                        Icon::new(IconName::CircleX),
                        cx,
                    )),
            )
            .child(Textarea::new(&self.body))
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child(match pending {
                        0 => "No pending comments".to_string(),
                        1 => "1 pending comment will be posted with this review".to_string(),
                        n => format!("{n} pending comments will be posted with this review"),
                    }))
                    .when(pending > 0, |this| {
                        this.child(
                            v_flex()
                                .max_h(gpui_kit::rems(10.))
                                .overflow_hidden()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().border)
                                .children(self.drafts.iter().take(12).map(|draft| {
                                    let (_, name) = split_path(&draft.path);
                                    h_flex()
                                        .px_2()
                                        .py_1()
                                        .gap_2()
                                        .text_xs()
                                        .border_b_1()
                                        .border_color(cx.theme().border)
                                        .child(
                                            div()
                                                .flex_none()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_color(muted)
                                                .child(match &draft.on {
                                                    _ if draft.reply_to.is_some() => {
                                                        format!("{name} (reply)")
                                                    }
                                                    Some(on) => format!(
                                                        "{name}:{} @ {}",
                                                        draft.line,
                                                        short_sha(on.commit(draft.side))
                                                    ),
                                                    None => format!("{name}:{}", draft.line),
                                                }),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().child(
                                            crate::format::first_line(&draft.body).to_string(),
                                        ))
                                })),
                        )
                    }),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Press a verdict's shortcut again to submit, or ⌘↩ in the summary."),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .when(pending > 0, |this| {
                        let review = self.review.clone();
                        this.child(
                            Button::new("discard-review")
                                .ghost()
                                .label("Discard…")
                                .text_color(cx.theme().danger)
                                .disabled(self.submitting)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.save_draft(cx);
                                    this.open = false;
                                    window.close_dialog(cx);
                                    let _ = review
                                        .update(cx, |review, cx| review.discard_review(window, cx));
                                })),
                        )
                        .child(div().flex_1())
                    })
                    .child(
                        Button::new("cancel-submit")
                            .label("Cancel")
                            .disabled(self.submitting)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_draft(cx);
                                this.open = false;
                                window.close_dialog(cx);
                            })),
                    )
                    .child(
                        Button::new("confirm-submit")
                            .primary()
                            .label(match self.verdict {
                                ReviewVerdict::Approve => "Approve",
                                ReviewVerdict::Comment => "Submit comments",
                                ReviewVerdict::RequestChanges => "Request changes",
                            })
                            .loading(self.submitting)
                            .disabled(self.submitting)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

impl SubmitDialog {
    fn save_draft(&self, cx: &mut Context<Self>) {
        let body = self.body.read(cx).value().to_string();
        let verdict = self.verdict;
        let _ = self.review.update(cx, |review, _| {
            let _ = review
                .store
                .save_draft_review(&review.reference, &DraftReview { body, verdict });
        });
    }
}

impl Review {
    pub fn open_submit_dialog(
        &mut self,
        verdict: Option<ReviewVerdict>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        if let Some(dialog) = self.submit_dialog.clone()
            && dialog.read(cx).open
        {
            if let Some(verdict) = verdict {
                dialog.update(cx, |dialog, cx| dialog.choose(verdict, window, cx));
            }
            return;
        }
        if !self.posting_drafts.is_empty() {
            cx.emit(ReviewEvent::Notify(
                "A comment is still being posted".into(),
            ));
            return;
        }
        if self.editor.is_some() {
            self.save_comment(window, cx);
        }
        let saved = self.store.draft_review(&self.reference).unwrap_or_default();
        let own_pull = loaded.pull.author == loaded.pull.viewer;
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 14)
                .placeholder("Summary (optional, Markdown)")
        });
        body.update(cx, |state, cx| {
            if !saved.body.is_empty() {
                state.set_value(saved.body.clone(), window, cx);
            }
        });
        let review_weak = cx.entity().downgrade();
        let drafts = self.drafts.clone();
        let dialog = cx.new(|_| SubmitDialog {
            review: review_weak,
            body: body.clone(),
            verdict: if own_pull {
                ReviewVerdict::Comment
            } else {
                verdict.unwrap_or(saved.verdict)
            },
            drafts,
            own_pull,
            submitting: false,
            open: true,
            error: None,
        });
        self.submit_dialog = Some(dialog.clone());
        let subscription = cx.subscribe_in(
            &body,
            window,
            |this, _, event: &gpui_kit::component::input::InputEvent, window, cx| {
                if let gpui_kit::component::input::InputEvent::PressEnter {
                    secondary: true, ..
                } = event
                    && let Some(dialog) = this.submit_dialog.clone()
                {
                    dialog.update(cx, |dialog, cx| dialog.submit(window, cx));
                }
            },
        );
        self.submit_subscription = Some(subscription);
        let title = format!("Review {}", self.reference);
        window.open_dialog(cx, move |dialog_builder, _, _| {
            let dialog = dialog.clone();
            let closing = dialog.clone();
            dialog_builder
                .title(title.clone())
                .w(gpui_kit::px(620.))
                .on_close(move |_, _, cx| closing.update(cx, |dialog, _| dialog.closed()))
                .content(move |content, _, _| content.child(dialog.clone()))
        });
        body.update(cx, |state, cx| state.focus(window, cx));
    }

    pub fn submit(
        &mut self,
        verdict: ReviewVerdict,
        body: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        self.submitting = true;
        cx.notify();
        let client = self.client.clone();
        let store = self.store.clone();
        let drafts = self.drafts.clone();
        let posting = drafts.clone();
        self.in_background(
            cx,
            move || {
                session::submit_review(&client, &store, &loaded, verdict, &body, &posting)?;
                anyhow::Ok(())
            },
            move |this, result, cx| {
                this.submitting = false;
                match result {
                    Ok(()) => {
                        let posted: Vec<i64> = drafts.iter().map(|draft| draft.id).collect();
                        if let Some(dialog) = this.submit_dialog.take() {
                            dialog.update(cx, |dialog, cx| {
                                dialog.finished(None, cx);
                                dialog.closed();
                            });
                        }
                        this.submit_subscription = None;
                        cx.emit(ReviewEvent::CloseDialog);
                        cx.emit(ReviewEvent::Notify(match verdict {
                            ReviewVerdict::Approve => "Approved".to_string(),
                            ReviewVerdict::Comment => "Review comments posted".to_string(),
                            ReviewVerdict::RequestChanges => "Changes requested".to_string(),
                        }));
                        this.refresh_after_posting(posted, cx);
                    }
                    Err(error) => {
                        if let Some(dialog) = &this.submit_dialog {
                            dialog.update(cx, |dialog, cx| {
                                dialog.finished(Some(format!("{error:#}")), cx)
                            });
                        }
                    }
                }
            },
        )
        .detach();
    }
}
