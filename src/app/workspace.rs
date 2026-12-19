use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _, Theme, TitleBar,
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    diff::DiffInlineUnit,
    h_flex,
    kbd::Kbd,
    resizable::{h_resizable, resizable_panel},
    status_bar::StatusBar,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _,
};

use super::inbox_view::{InboxEvent, InboxView};
use super::palette;
use super::review::{Review, ReviewEvent};
use super::*;
use crate::github::Client;
use crate::model::{PullRef, ReviewVerdict};
use crate::store::Store;

fn set_appearance(appearance: crate::config::Appearance, cx: &mut gpui_kit::App) {
    cx.global::<Settings>().appearance.set(appearance);
    super::theming::apply_appearance(appearance, cx);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarTab {
    Inbox,
    Files,
    Conversation,
    Commits,
}

pub struct Workspace {
    client: Client,
    store: Store,
    inbox: Entity<InboxView>,
    reviews: Vec<(PullRef, Entity<Review>)>,
    current: Option<PullRef>,
    sidebar_visible: bool,
    sidebar_tab: SidebarTab,
    zen: bool,
    status: Option<String>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

const MAX_CACHED_REVIEWS: usize = 6;

impl Workspace {
    pub fn new(
        client: Client,
        store: Store,
        initial: Option<PullRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        window.set_window_title("ogre");
        Theme::sync_scrollbar_appearance(cx);
        let inbox = cx.new(|cx| InboxView::new(client.clone(), store.clone(), None, cx));
        let subscriptions = vec![
            cx.subscribe_in(
                &inbox,
                window,
                |this, _, event: &InboxEvent, window, cx| match event {
                    InboxEvent::Open(reference) => this.open_pull(reference.clone(), window, cx),
                    InboxEvent::Notify(text) => window.push_notification(text.clone(), cx),
                },
            ),
            cx.observe_window_appearance(window, |_, window, cx| {
                if cx.global::<Settings>().appearance.get() == crate::config::Appearance::System {
                    Theme::sync_system_appearance(Some(window), cx);
                }
            }),
        ];
        let focus_handle = cx.focus_handle();
        let mut this = Self {
            client,
            store,
            inbox,
            reviews: Vec::new(),
            current: None,
            sidebar_visible: true,
            sidebar_tab: SidebarTab::Inbox,
            zen: false,
            status: None,
            focus_handle,
            _subscriptions: subscriptions,
        };
        match initial {
            Some(reference) => this.open_pull(reference, window, cx),
            None => this.inbox.read(cx).focus_handle(cx).focus(window, cx),
        }
        this
    }

    fn current_review(&self) -> Option<&Entity<Review>> {
        let current = self.current.as_ref()?;
        self.reviews
            .iter()
            .find(|(reference, _)| reference == current)
            .map(|(_, review)| review)
    }

    pub fn open_pull(&mut self, reference: PullRef, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.reviews.iter().position(|(r, _)| r == &reference) {
            let entry = self.reviews.remove(ix);
            self.reviews.push(entry);
        } else {
            let review = cx.new(|cx| {
                Review::new(
                    self.client.clone(),
                    self.store.clone(),
                    reference.clone(),
                    window,
                    cx,
                )
            });
            self._subscriptions.push(cx.subscribe_in(
                &review,
                window,
                |this, _, event: &ReviewEvent, window, cx| match event {
                    ReviewEvent::Status(text) => {
                        this.status = Some(text.clone());
                        cx.notify();
                    }
                    ReviewEvent::Notify(text) => window.push_notification(text.clone(), cx),
                    ReviewEvent::Title(title) => {
                        window.set_window_title(&format!("{title} — ogre"));
                    }
                    ReviewEvent::Changed => cx.notify(),
                    ReviewEvent::CloseDialog => window.close_dialog(cx),
                    ReviewEvent::ShowConversation => this.show_tab(SidebarTab::Conversation, cx),
                },
            ));
            self.reviews.push((reference.clone(), review));
            if self.reviews.len() > MAX_CACHED_REVIEWS {
                self.reviews.remove(0);
            }
        }
        self.current = Some(reference.clone());
        self.sidebar_tab = SidebarTab::Files;
        self.inbox
            .update(cx, |inbox, cx| inbox.set_current(Some(reference), cx));
        if let Some(review) = self.current_review() {
            review.update(cx, |review, cx| review.focus_diff(window, cx));
        }
        cx.notify();
    }

    fn show_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current.is_some() {
            self.sidebar_visible = true;
            self.sidebar_tab = SidebarTab::Inbox;
        }
        self.inbox.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn show_tab(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.sidebar_tab = tab;
        cx.notify();
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        if !self.sidebar_visible {
            self.focus_main(window, cx);
        }
        cx.notify();
    }

    fn toggle_zen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.zen = !self.zen;
        let zen = self.zen;
        self.with_review(cx, |review, cx| review.set_zen(zen, cx));
        if self.zen {
            self.focus_main(window, cx);
        }
        cx.notify();
    }

    fn focus_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.current_review() {
            Some(review) => review.update(cx, |review, cx| review.focus_diff(window, cx)),
            None => self.inbox.read(cx).focus_handle(cx).focus(window, cx),
        }
    }

    fn close_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.current = None;
        self.sidebar_tab = SidebarTab::Inbox;
        window.set_window_title("ogre");
        self.inbox.update(cx, |inbox, cx| {
            inbox.set_current(None, cx);
            inbox.refresh(cx);
        });
        self.inbox.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn with_review(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Review, &mut Context<Review>),
    ) {
        if let Some(review) = self.current_review() {
            review.update(cx, f);
        }
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.current_review().cloned() else {
            return;
        };
        let handled = review.update(cx, |review, cx| review.escape(window, cx));
        if !handled {
            if self.zen {
                self.zen = false;
                cx.notify();
            } else {
                self.close_review(window, cx);
            }
        }
    }

    fn open_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = crate::config::config_path();
        if !path.exists() {
            match crate::config::write_default() {
                Ok(_) => {}
                Err(error) => {
                    window.push_notification(format!("Couldn't create config: {error}"), cx);
                    return;
                }
            }
        }
        cx.open_url(&format!("file://{}", path.display()));
        window.push_notification(
            format!("Opened {}; restart ogre to apply changes", path.display()),
            cx,
        );
    }

    fn list_move(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.inbox.read(cx).focus_handle(cx).is_focused(window) {
            self.inbox
                .update(cx, |inbox, cx| inbox.move_selection(direction, cx));
        } else {
            self.with_review(cx, |review, cx| {
                if review.commits_focus.is_focused(window) {
                    review.move_revision(direction, window, cx)
                } else {
                    review.move_file(direction, cx)
                }
            });
        }
    }

    fn list_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inbox.read(cx).focus_handle(cx).is_focused(window) {
            self.inbox.update(cx, |inbox, cx| inbox.open_selected(cx));
        } else {
            self.with_review(cx, |review, cx| review.focus_diff(window, cx));
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        match self.current_review().cloned() {
            Some(review) => review.update(cx, |review, cx| review.refresh(cx)),
            None => self.inbox.update(cx, |inbox, cx| inbox.refresh(cx)),
        }
    }

    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let review = self.current_review().cloned();
        let files = review
            .as_ref()
            .map(|review| review.read(cx).file_paths())
            .unwrap_or_default();
        let pulls = self.inbox.read(cx).entries();
        palette::open(
            cx.entity().downgrade(),
            review.map(|r| r.downgrade()),
            files,
            pulls,
            window,
            cx,
        );
    }

    pub fn dispatch(
        &mut self,
        action: &dyn gpui_kit::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        window.dispatch_action(action.boxed_clone(), cx);
    }

    fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let review = self.current_review().cloned();
        let unread = self.inbox.read(cx).unread_count();
        let has_review = review.is_some();
        let tabs = [
            (
                SidebarTab::Inbox,
                "Inbox",
                &ShowInbox as &dyn gpui_kit::Action,
                true,
            ),
            (SidebarTab::Files, "Files", &ShowFiles, has_review),
            (
                SidebarTab::Conversation,
                "Activity",
                &ShowConversation,
                has_review,
            ),
            (SidebarTab::Commits, "Commits", &ShowCommits, has_review),
        ];
        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                h_flex()
                    .h_10()
                    .flex_none()
                    .px_3()
                    .gap_1()
                    .child(h_flex().flex_1().gap_0p5().children(tabs.into_iter().map(
                        |(tab, label, action, enabled)| {
                            let active = self.sidebar_tab == tab;
                            let count = (tab == SidebarTab::Inbox && unread > 0).then_some(unread);
                            Button::new(SharedString::from(format!("tab-{label}")))
                                .ghost()
                                .xsmall()
                                .disabled(!enabled)
                                .tooltip_with_action(label, action, Some(CONTEXT))
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(if active {
                                            cx.theme().foreground
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .child(label)
                                        .when_some(count, |this, count| {
                                            this.child(
                                                div()
                                                    .px_1()
                                                    .rounded_full()
                                                    .bg(cx.theme().primary.opacity(0.16))
                                                    .text_color(cx.theme().primary)
                                                    .child(format!("{count}")),
                                            )
                                        }),
                                )
                                .when(active, |this| this.bg(cx.theme().sidebar_accent))
                                .on_click(cx.listener(move |this, _, _, cx| this.show_tab(tab, cx)))
                        },
                    )))
                    .when(self.sidebar_tab == SidebarTab::Inbox, |this| {
                        this.child(
                            Button::new("sidebar-mark-read")
                                .ghost()
                                .xsmall()
                                .icon(gpui_kit::assets::IconName::CheckCheck)
                                .accessibility_label("Mark inbox as read")
                                .tooltip_with_action(
                                    "Mark inbox as read",
                                    &MarkInboxRead,
                                    Some(CONTEXT),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.inbox.update(cx, |inbox, cx| inbox.mark_all_read(cx));
                                    window.push_notification("Inbox marked as read", cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("sidebar-refresh")
                            .ghost()
                            .xsmall()
                            .icon(IconName::RefreshCw)
                            .accessibility_label("Refresh")
                            .tooltip_with_action("Refresh", &Refresh, Some(CONTEXT))
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(match (self.sidebar_tab, review) {
                        (SidebarTab::Files, Some(review)) => {
                            review.update(cx, |review, cx| review.render_files(window, cx))
                        }
                        (SidebarTab::Conversation, Some(review)) => {
                            review.update(cx, |review, cx| review.render_conversation(window, cx))
                        }
                        (SidebarTab::Commits, Some(review)) => {
                            review.update(cx, |review, cx| review.render_commits(window, cx))
                        }
                        _ => self
                            .inbox
                            .update(cx, |inbox, cx| inbox.render_list(true, window, cx)),
                    }),
            )
            .into_any_element()
    }

    fn render_main(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.current_review().cloned() {
            Some(review) => review.into_any_element(),
            None => h_flex()
                .size_full()
                .min_h_0()
                .justify_center()
                .bg(cx.theme().sidebar)
                .child(
                    v_flex()
                        .h_full()
                        .w_full()
                        .max_w(gpui_kit::rems(56.))
                        .min_h_0()
                        .child(
                            h_flex()
                                .h_12()
                                .flex_none()
                                .px_4()
                                .gap_3()
                                .items_end()
                                .pb_2()
                                .child(div().text_lg().font_semibold().child("Inbox"))
                                .child(div().flex_1())
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .when_some(
                                            Kbd::binding_for_action(
                                                &CommandPalette,
                                                Some(CONTEXT),
                                                window,
                                            ),
                                            |this, kbd| this.child(kbd).child("commands"),
                                        ),
                                )
                                .child(
                                    Button::new("inbox-mark-read")
                                        .ghost()
                                        .xsmall()
                                        .icon(gpui_kit::assets::IconName::CheckCheck)
                                        .label("Mark all read")
                                        .tooltip_with_action(
                                            "Mark inbox as read",
                                            &MarkInboxRead,
                                            Some(CONTEXT),
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.inbox
                                                .update(cx, |inbox, cx| inbox.mark_all_read(cx));
                                            window.push_notification("Inbox marked as read", cx);
                                        })),
                                ),
                        )
                        .child(
                            div().flex_1().min_h_0().child(
                                self.inbox
                                    .update(cx, |inbox, cx| inbox.render_list(false, window, cx)),
                            ),
                        ),
                )
                .into_any_element(),
        }
    }

    fn render_title(&self, cx: &mut Context<Self>) -> AnyElement {
        let review = self.current_review().map(|review| review.read(cx));
        let muted = cx.theme().muted_foreground;
        h_flex()
            .size_full()
            .px_1()
            .pr_3()
            .gap_2()
            .min_w_0()
            .text_sm()
            .child(div().font_semibold().flex_none().child("ogre"))
            .when_some(review, |this, review| {
                let reference = review.reference();
                this.child(div().text_color(muted.opacity(0.5)).child("/"))
                    .child(
                        div()
                            .text_color(muted)
                            .flex_none()
                            .child(format!("{}/{}", reference.owner, reference.repo)),
                    )
                    .child(div().text_color(muted.opacity(0.5)).child("/"))
                    .child(
                        div()
                            .text_color(muted)
                            .flex_none()
                            .child(format!("#{}", reference.number)),
                    )
                    .child(div().min_w_0().truncate().child(review.title()))
            })
            .child(div().flex_1())
            .into_any_element()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rem = window.rem_size();
        let status_right = self
            .current_review()
            .map(|review| review.read(cx).status_line())
            .unwrap_or_default();
        let sidebar_visible = self.sidebar_visible && !self.zen && self.current.is_some();
        v_flex()
            .id("ogre")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(|_: &Quit, _, cx| cx.quit())
            .on_action(
                cx.listener(|this, _: &CommandPalette, window, cx| this.open_palette(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleSidebar, window, cx| this.toggle_sidebar(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleZen, window, cx| this.toggle_zen(window, cx)))
            .on_action(cx.listener(|this, _: &ShowInbox, window, cx| this.show_inbox(window, cx)))
            .on_action(
                cx.listener(|this, _: &ShowFiles, _, cx| this.show_tab(SidebarTab::Files, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowConversation, _, cx| {
                this.show_tab(SidebarTab::Conversation, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowCommits, _, cx| this.show_tab(SidebarTab::Commits, cx)),
            )
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.escape(window, cx)))
            .on_action(cx.listener(|this, _: &NextFile, _, cx| {
                this.with_review(cx, |r, cx| r.move_file(1, cx))
            }))
            .on_action(cx.listener(|this, _: &PreviousFile, _, cx| {
                this.with_review(cx, |r, cx| r.move_file(-1, cx))
            }))
            .on_action(cx.listener(|this, _: &NextChange, _, cx| {
                this.with_review(cx, |r, cx| r.next_change(cx))
            }))
            .on_action(cx.listener(|this, _: &PreviousChange, _, cx| {
                this.with_review(cx, |r, cx| r.previous_change(cx))
            }))
            .on_action(cx.listener(|this, _: &NextThread, _, cx| {
                this.with_review(cx, |r, cx| r.move_thread(1, cx))
            }))
            .on_action(cx.listener(|this, _: &PreviousThread, _, cx| {
                this.with_review(cx, |r, cx| r.move_thread(-1, cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleViewed, _, cx| {
                this.with_review(cx, |r, cx| r.toggle_viewed(cx))
            }))
            .on_action(cx.listener(|this, _: &CommentOnSelection, window, cx| {
                this.with_review(cx, |r, cx| r.comment_on_selection(window, cx))
            }))
            .on_action(cx.listener(|this, _: &SplitMode, _, cx| {
                this.with_review(cx, |r, cx| r.set_split(true, cx))
            }))
            .on_action(cx.listener(|this, _: &UnifiedMode, _, cx| {
                this.with_review(cx, |r, cx| r.set_split(false, cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleMarkdownPreview, _, cx| {
                this.with_review(cx, |r, cx| r.toggle_markdown_preview(cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleWrap, _, cx| {
                this.with_review(cx, |r, cx| r.toggle_wrap(cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleLineNumbers, _, cx| {
                this.with_review(cx, |r, cx| r.toggle_line_numbers(cx))
            }))
            .on_action(cx.listener(|this, _: &ExpandContext, _, cx| {
                this.with_review(cx, |r, cx| r.expand_context(true, cx))
            }))
            .on_action(cx.listener(|this, _: &CollapseContext, _, cx| {
                this.with_review(cx, |r, cx| r.expand_context(false, cx))
            }))
            .on_action(cx.listener(|this, _: &InlineWords, _, cx| {
                this.with_review(cx, |r, cx| {
                    r.set_inline_unit(Some(DiffInlineUnit::Word), cx)
                })
            }))
            .on_action(cx.listener(|this, _: &InlineCharacters, _, cx| {
                this.with_review(cx, |r, cx| {
                    r.set_inline_unit(Some(DiffInlineUnit::Character), cx)
                })
            }))
            .on_action(cx.listener(|this, _: &InlineLines, _, cx| {
                this.with_review(cx, |r, cx| r.set_inline_unit(None, cx))
            }))
            .on_action(cx.listener(|this, _: &ContextThree, _, cx| {
                this.with_review(cx, |r, cx| r.set_context_lines(Some(3), cx))
            }))
            .on_action(cx.listener(|this, _: &ContextTen, _, cx| {
                this.with_review(cx, |r, cx| r.set_context_lines(Some(10), cx))
            }))
            .on_action(cx.listener(|this, _: &ContextAll, _, cx| {
                this.with_review(cx, |r, cx| r.set_context_lines(None, cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleRebased, _, cx| {
                this.with_review(cx, |r, cx| r.toggle_rebased(cx))
            }))
            .on_action(cx.listener(|this, _: &IgnorePull, window, cx| {
                if this.sidebar_tab == SidebarTab::Inbox
                    || this.inbox.read(cx).focus_handle(cx).is_focused(window)
                {
                    this.inbox
                        .update(cx, |inbox, cx| inbox.toggle_selected_ignored(cx))
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleIgnoredPulls, _, cx| {
                this.inbox
                    .update(cx, |inbox, cx| inbox.toggle_show_ignored(cx))
            }))
            .on_action(cx.listener(|this, _: &Find, window, cx| {
                this.with_review(cx, |r, cx| r.open_search(window, cx))
            }))
            .on_action(cx.listener(|this, _: &DiscardReview, window, cx| {
                this.with_review(cx, |r, cx| r.discard_review(window, cx))
            }))
            .on_action(cx.listener(|this, _: &NextCommit, window, cx| {
                this.with_review(cx, |r, cx| r.step_commit(1, window, cx))
            }))
            .on_action(cx.listener(|this, _: &PreviousCommit, window, cx| {
                this.with_review(cx, |r, cx| r.step_commit(-1, window, cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleSinceLastVisit, window, cx| {
                this.with_review(cx, |r, cx| r.toggle_since_last_visit(window, cx))
            }))
            .on_action(cx.listener(|this, _: &CloseReview, window, cx| {
                if this.current.is_some() {
                    this.close_review(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenConfig, window, cx| this.open_config(window, cx)))
            .on_action(cx.listener(|this, _: &MarkInboxRead, window, cx| {
                this.inbox.update(cx, |inbox, cx| inbox.mark_all_read(cx));
                window.push_notification("Inbox marked as read", cx);
            }))
            .on_action(cx.listener(|this, _: &ListUp, window, cx| this.list_move(-1, window, cx)))
            .on_action(cx.listener(|this, _: &ListDown, window, cx| this.list_move(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &ListConfirm, window, cx| this.list_confirm(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleHeader, _, cx| {
                this.with_review(cx, |r, cx| r.toggle_header(cx))
            }))
            .on_action(cx.listener(|this, _: &SubmitReview, window, cx| {
                this.with_review(cx, |r, cx| r.open_submit_dialog(None, window, cx))
            }))
            .on_action(cx.listener(|this, _: &SubmitApprove, window, cx| {
                this.with_review(cx, |r, cx| {
                    r.open_submit_dialog(Some(ReviewVerdict::Approve), window, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &SubmitRequestChanges, window, cx| {
                this.with_review(cx, |r, cx| {
                    r.open_submit_dialog(Some(ReviewVerdict::RequestChanges), window, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &MarkAllSeen, _, cx| {
                this.with_review(cx, |r, cx| r.mark_all_seen(cx))
            }))
            .on_action(cx.listener(|this, _: &OpenInBrowser, _, cx| {
                this.with_review(cx, |r, cx| r.open_in_browser(cx))
            }))
            .on_action(cx.listener(|this, _: &CopyPullUrl, window, cx| {
                if let Some(review) = this.current_review() {
                    let url = review.read(cx).url();
                    cx.write_to_clipboard(ClipboardItem::new_string(url));
                    window.push_notification("Pull request URL copied", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &GoToDefinition, window, cx| {
                this.with_review(cx, |r, cx| r.go_to_definition(window, cx))
            }))
            .on_action(cx.listener(|this, _: &FindReferences, window, cx| {
                this.with_review(cx, |r, cx| r.find_references(window, cx))
            }))
            .on_action(cx.listener(|this, _: &ShowHover, window, cx| {
                this.with_review(cx, |r, cx| r.show_hover(window, cx))
            }))
            .on_action(cx.listener(|this, _: &StartLanguageServer, _, cx| {
                this.with_review(cx, |r, cx| r.start_language_server(cx))
            }))
            .on_action(cx.listener(|this, _: &ClosePeek, window, cx| {
                this.with_review(cx, |r, cx| r.close_peek(window, cx))
            }))
            .on_action(cx.listener(|this, _: &Back, window, cx| {
                this.with_review(cx, |r, cx| r.back(window, cx))
            }))
            .on_action(cx.listener(|this, _: &FocusDiff, window, cx| {
                this.with_review(cx, |r, cx| r.focus_diff(window, cx))
            }))
            .on_action(cx.listener(|_, _: &LightAppearance, _, cx| {
                set_appearance(crate::config::Appearance::Light, cx);
            }))
            .on_action(cx.listener(|_, _: &DarkAppearance, _, cx| {
                set_appearance(crate::config::Appearance::Dark, cx);
            }))
            .on_action(cx.listener(|_, _: &SystemAppearance, _, cx| {
                set_appearance(crate::config::Appearance::System, cx);
            }))
            .child(TitleBar::new().child(self.render_title(cx)))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable(if sidebar_visible {
                        "ogre-panes-sidebar"
                    } else {
                        "ogre-panes"
                    })
                    .when(sidebar_visible, |this| {
                        this.child(
                            resizable_panel()
                                .size(rem * 20.)
                                .size_range(rem * 14. ..rem * 34.)
                                .child(self.render_sidebar(window, cx)),
                        )
                    })
                    .child(
                        resizable_panel()
                            .size_range(rem * 30. ..rem * 400.)
                            .child(self.render_main(window, cx)),
                    ),
                ),
            )
            .when(!self.zen, |this| {
                this.child(
                    StatusBar::new()
                        .left(
                            Button::new("toggle-sidebar")
                                .ghost()
                                .small()
                                .toggled(self.sidebar_visible)
                                .icon(if self.sidebar_visible {
                                    IconName::PanelLeftClose
                                } else {
                                    IconName::PanelLeftOpen
                                })
                                .accessibility_label("Toggle sidebar")
                                .tooltip_with_action(
                                    "Toggle sidebar",
                                    &ToggleSidebar,
                                    Some(CONTEXT),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_sidebar(window, cx)
                                })),
                        )
                        .left(
                            div()
                                .text_xs()
                                .min_w_0()
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(self.status.clone().unwrap_or_default()),
                        )
                        .right(
                            h_flex()
                                .gap_3()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .children(status_right.into_iter().map(|text| div().child(text)))
                                .child(
                                    Button::new("palette")
                                        .ghost()
                                        .small()
                                        .icon(gpui_kit::assets::IconName::Command)
                                        .accessibility_label("Command palette")
                                        .tooltip_with_action(
                                            "Command palette",
                                            &CommandPalette,
                                            Some(CONTEXT),
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_palette(window, cx)
                                        })),
                                ),
                        ),
                )
            })
    }
}
