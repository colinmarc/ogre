use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, Theme,
    TitleBar, WindowExt as _,
    button::{Button, ButtonVariants as _},
    diff::DiffInlineUnit,
    h_flex,
    kbd::Kbd,
    resizable::{h_resizable, resizable_panel},
    status_bar::StatusBar,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _,
};

use super::activity::List;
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
    Files,
    Comments,
    Commits,
    Activity,
}

pub struct Workspace {
    client: Client,
    store: Store,
    inbox: Entity<InboxView>,
    /// Open reviews, least recently shown first.
    reviews: Vec<OpenReview>,
    current: Option<PullRef>,
    sidebar_visible: bool,
    sidebar_tab: SidebarTab,
    zen: bool,
    status: Option<String>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
    _refresh: Task<()>,
}

const MAX_CACHED_REVIEWS: usize = 6;

/// How often the inbox, and with it the review on screen, is fetched again
/// without being asked.
const REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

struct OpenReview {
    reference: PullRef,
    review: Entity<Review>,
    _subscription: Subscription,
}

/// Adds handlers for actions that are forwarded to the review being shown,
/// if any.
macro_rules! review_actions {
    ($element:expr, $cx:ident, {
        $($action:ty => |$review:ident, $window:pat_param, $review_cx:ident| $body:expr),* $(,)?
    }) => {
        $element$(.on_action($cx.listener(|this, _: &$action, $window, cx| {
            this.with_review(cx, |$review, $review_cx| $body)
        })))*
    };
}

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
        let inbox = cx.new(|cx| InboxView::new(client.clone(), store.clone(), None, window, cx));
        let subscriptions = vec![
            cx.subscribe_in(
                &inbox,
                window,
                |this, _, event: &InboxEvent, window, cx| match event {
                    InboxEvent::Open(reference) => this.open_pull(reference.clone(), window, cx),
                    InboxEvent::Notify(text) => window.push_notification(text.clone(), cx),
                    InboxEvent::Refreshed => this.inbox_refreshed(window, cx),
                },
            ),
            cx.observe_window_appearance(window, |_, window, cx| {
                if cx.global::<Settings>().appearance.get() == crate::config::Appearance::System {
                    Theme::sync_system_appearance(Some(window), cx);
                }
            }),
        ];
        let refresh = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                let refreshed = this.update(cx, |this, cx| {
                    this.inbox.update(cx, |inbox, cx| inbox.refresh(cx));
                });
                if refreshed.is_err() {
                    break;
                }
            }
        });
        let focus_handle = cx.focus_handle();
        let mut this = Self {
            client,
            store,
            inbox,
            reviews: Vec::new(),
            current: None,
            sidebar_visible: true,
            sidebar_tab: SidebarTab::Files,
            zen: false,
            status: None,
            focus_handle,
            _subscriptions: subscriptions,
            _refresh: refresh,
        };
        match initial {
            Some(reference) => this.open_pull(reference, window, cx),
            None => this.focus_inbox(window, cx),
        }
        this
    }

    fn current_review(&self) -> Option<&Entity<Review>> {
        let current = self.current.as_ref()?;
        self.reviews
            .iter()
            .find(|open| &open.reference == current)
            .map(|open| &open.review)
    }

    fn is_current(&self, review: &Entity<Review>) -> bool {
        self.current_review() == Some(review)
    }

    fn review_event(
        &mut self,
        review: &Entity<Review>,
        event: &ReviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Reviews keep loading after you switch away from them. What they
        // have to say about the window only counts while they are shown.
        let current = self.is_current(review);
        match event {
            ReviewEvent::Status(text) if current => {
                self.status = Some(text.clone());
                cx.notify();
            }
            ReviewEvent::Title(title) if current => {
                window.set_window_title(&format!("{title} — ogre"));
            }
            ReviewEvent::ShowActivity if current => self.show_tab(SidebarTab::Activity, cx),
            ReviewEvent::CloseDialog if current => window.close_dialog(cx),
            ReviewEvent::Status(_)
            | ReviewEvent::Title(_)
            | ReviewEvent::ShowActivity
            | ReviewEvent::CloseDialog => {}
            ReviewEvent::Notify(text) => window.push_notification(text.clone(), cx),
            ReviewEvent::Changed => cx.notify(),
        }
    }

    /// Brings the review on screen up to date along with the inbox. Only
    /// while the window is in front: loading a review marks what it shows as
    /// seen, which nobody has if they are elsewhere.
    fn inbox_refreshed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            return;
        }
        let Some(review) = self.current_review().cloned() else {
            return;
        };
        if review.update(cx, |review, cx| review.refresh_quietly(cx)) {
            let reference = review.read(cx).reference().clone();
            self.inbox
                .update(cx, |inbox, cx| inbox.mark_read(&reference, cx));
        }
    }

    pub fn open_pull(&mut self, reference: PullRef, window: &mut Window, cx: &mut Context<Self>) {
        let was_unread = self
            .inbox
            .update(cx, |inbox, cx| inbox.mark_read(&reference, cx));
        if let Some(ix) = self
            .reviews
            .iter()
            .position(|open| open.reference == reference)
        {
            let open = self.reviews.remove(ix);
            if was_unread {
                // Something happened since this review was loaded. Reloading
                // shows it, and moves the visit past it.
                open.review.update(cx, |review, cx| review.refresh(cx));
            }
            let review = open.review.read(cx);
            self.status = None;
            window.set_window_title(&match review.window_title() {
                Some(title) => format!("{title} — ogre"),
                None => "ogre".to_string(),
            });
            self.reviews.push(open);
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
            let subscription = cx.subscribe_in(
                &review,
                window,
                |this, review, event: &ReviewEvent, window, cx| {
                    this.review_event(review, event, window, cx)
                },
            );
            self.reviews.push(OpenReview {
                reference: reference.clone(),
                review,
                _subscription: subscription,
            });
            if self.reviews.len() > MAX_CACHED_REVIEWS {
                self.reviews.remove(0);
            }
        }
        self.current = Some(reference.clone());
        self.sidebar_tab = SidebarTab::Files;
        self.inbox
            .update(cx, |inbox, cx| inbox.set_current(Some(reference), cx));
        let zen = self.zen;
        self.with_review(cx, |review, cx| {
            if zen {
                review.set_zen(true, cx);
            }
            review.focus_diff(window, cx)
        });
        cx.notify();
    }

    /// Moves the keyboard to the inbox's filter, ready to search.
    fn focus_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inbox
            .update(cx, |inbox, cx| inbox.focus_filter(window, cx));
    }

    fn show_tab(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.sidebar_tab = tab;
        cx.notify();
    }

    /// Shows a tab and puts the keyboard in its list, for the arrow keys to
    /// go straight to work.
    fn open_tab(&mut self, tab: SidebarTab, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(tab, cx);
        if let Some(review) = self.current_review() {
            let review = review.read(cx);
            let focus = match tab {
                SidebarTab::Comments => Some(&review.nav(List::Comments).focus),
                SidebarTab::Commits => Some(&review.commits_focus),
                SidebarTab::Activity => Some(&review.nav(List::Activity).focus),
                SidebarTab::Files => None,
            };
            if let Some(focus) = focus.cloned() {
                focus.focus(window, cx);
            }
        }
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
            None => self.focus_inbox(window, cx),
        }
    }

    /// Leaves the pull request on screen for the inbox, which takes the
    /// whole window. The pull request stays loaded, to come back to.
    fn show_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.current = None;
        self.status = None;
        window.set_window_title("ogre");
        self.inbox
            .update(cx, |inbox, cx| inbox.set_current(None, cx));
        self.focus_inbox(window, cx);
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
                self.toggle_zen(window, cx);
            } else {
                self.show_inbox(window, cx);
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
        if self.inbox.read(cx).has_focus(window, cx) {
            self.inbox
                .update(cx, |inbox, cx| inbox.move_selection(direction, cx));
        } else {
            self.with_review(cx, |review, cx| {
                if review.commits_focus.is_focused(window) {
                    review.move_revision(direction, window, cx)
                } else if let Some(list) = review.focused_list(window) {
                    review.move_list(list, direction, window, cx)
                } else {
                    review.move_file(direction, cx)
                }
            });
        }
    }

    fn list_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inbox.read(cx).has_focus(window, cx) {
            self.inbox.update(cx, |inbox, cx| inbox.open_selected(cx));
        } else {
            self.with_review(cx, |review, cx| {
                if let Some(list) = review.focused_list(window) {
                    review.confirm_list(list, window, cx)
                } else {
                    review.focus_diff(window, cx)
                }
            });
        }
    }

    fn mark_inbox_read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inbox.update(cx, |inbox, cx| inbox.mark_all_read(cx));
        window.push_notification("Inbox marked as read", cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(review) = self.current_review().cloned() {
            review.update(cx, |review, cx| review.refresh(cx));
        }
        self.inbox.update(cx, |inbox, cx| inbox.refresh(cx));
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
        let has_review = review.is_some();
        let open_threads = review.as_ref().map_or(0, |r| r.read(cx).open_threads());
        let new_comments = review.as_ref().map_or(0, |r| r.read(cx).new_comments());
        let has_news = review.as_ref().is_some_and(|r| r.read(cx).has_news());
        let tabs = [
            (
                SidebarTab::Files,
                "Files",
                &ShowFiles as &dyn gpui_kit::Action,
            ),
            (SidebarTab::Comments, "Comments", &ShowComments),
            (SidebarTab::Commits, "Commits", &ShowCommits),
            (SidebarTab::Activity, "Activity", &ShowActivity),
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
                    .px_2()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_0p5()
                            .children(tabs.into_iter().map(|(tab, label, action)| {
                                let active = self.sidebar_tab == tab;
                                // What is new counts for more than what is
                                // open, and the list itself says both.
                                let comments = tab == SidebarTab::Comments;
                                let new_count =
                                    (comments && new_comments > 0).then_some(new_comments);
                                let quiet_count =
                                    (comments && new_count.is_none() && open_threads > 0)
                                        .then_some(open_threads);
                                let tooltip = match (new_count, quiet_count) {
                                    (Some(new), _) => {
                                        format!("{label} · {new} new since your last visit")
                                    }
                                    (None, Some(open)) => format!("{label} · {open} open"),
                                    (None, None) => label.to_string(),
                                };
                                Button::new(SharedString::from(format!("tab-{label}")))
                                    .ghost()
                                    .xsmall()
                                    .disabled(!has_review)
                                    .tooltip_with_action(tooltip, action, Some(CONTEXT))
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
                                            .when_some(quiet_count, |this, count| {
                                                this.child(
                                                    div()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(format!("{count}")),
                                                )
                                            })
                                            .when_some(new_count, |this, count| {
                                                this.child(
                                                    div()
                                                        .text_color(cx.theme().primary)
                                                        .child(format!("{count}")),
                                                )
                                            }),
                                    )
                                    .when(active, |this| this.bg(cx.theme().sidebar_accent))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_tab(tab, window, cx)
                                    }))
                            })),
                    )
                    .when(has_news, |this| {
                        this.child(
                            Button::new("mark-seen")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(gpui_kit::assets::IconName::CheckCheck))
                                .accessibility_label("Mark as seen")
                                .tooltip_with_action(
                                    "Mark everything as seen",
                                    &MarkAllSeen,
                                    Some(CONTEXT),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(review) = this.current_review().cloned() {
                                        review.update(cx, |review, cx| review.mark_all_seen(cx));
                                    }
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
                        (SidebarTab::Comments, Some(review)) => {
                            review.update(cx, |review, cx| review.render_comment_list(window, cx))
                        }
                        (SidebarTab::Commits, Some(review)) => {
                            review.update(cx, |review, cx| review.render_commits(window, cx))
                        }
                        (SidebarTab::Activity, Some(review)) => {
                            review.update(cx, |review, cx| review.render_activity(window, cx))
                        }
                        (_, None) => div().into_any_element(),
                    }),
            )
            .into_any_element()
    }

    /// The way from a pull request back to the inbox, which says how much
    /// in it is unread.
    fn render_inbox_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let unread = self.inbox.read(cx).unread_count();
        let in_inbox = self.current.is_none();
        Button::new("show-inbox")
            .ghost()
            .small()
            .accessibility_label("Inbox")
            .tooltip_with_action("Inbox", &ShowInbox, Some(CONTEXT))
            .child(
                h_flex()
                    .gap_1()
                    .text_xs()
                    .font_medium()
                    .child(
                        Icon::new(gpui_kit::assets::IconName::Inbox)
                            .small()
                            .text_color(if in_inbox {
                                cx.theme().foreground
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
                    // Inside the inbox the list itself says what is unread.
                    .when(unread > 0 && !in_inbox, |this| {
                        this.child(
                            div()
                                .px_1()
                                .rounded_full()
                                .bg(cx.theme().primary.opacity(0.16))
                                .text_color(cx.theme().primary)
                                .child(format!("{unread}")),
                        )
                    }),
            )
            .on_click(cx.listener(|this, _, window, cx| this.show_inbox(window, cx)))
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
                                            this.mark_inbox_read(window, cx)
                                        })),
                                ),
                        )
                        .child(
                            div().flex_1().min_h_0().child(
                                self.inbox
                                    .update(cx, |inbox, cx| inbox.render_list(window, cx)),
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
        let root = v_flex()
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
            .on_action(cx.listener(|this, _: &ShowComments, window, cx| {
                this.open_tab(SidebarTab::Comments, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowCommits, window, cx| {
                this.open_tab(SidebarTab::Commits, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowActivity, window, cx| {
                this.open_tab(SidebarTab::Activity, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.escape(window, cx)))
            .on_action(cx.listener(|this, _: &IgnorePull, window, cx| {
                if this.current.is_none() || this.inbox.read(cx).has_focus(window, cx) {
                    this.inbox
                        .update(cx, |inbox, cx| inbox.toggle_selected_ignored(cx))
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleIgnoredPulls, _, cx| {
                this.inbox
                    .update(cx, |inbox, cx| inbox.toggle_show_ignored(cx))
            }))
            .on_action(cx.listener(|this, _: &CloseReview, window, cx| {
                if this.current.is_some() {
                    this.show_inbox(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenConfig, window, cx| this.open_config(window, cx)))
            .on_action(
                cx.listener(|this, _: &MarkInboxRead, window, cx| this.mark_inbox_read(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ListUp, window, cx| this.list_move(-1, window, cx)))
            .on_action(cx.listener(|this, _: &ListDown, window, cx| this.list_move(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &ListConfirm, window, cx| this.list_confirm(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CopyPullUrl, window, cx| {
                if let Some(review) = this.current_review() {
                    let url = review.read(cx).url();
                    cx.write_to_clipboard(ClipboardItem::new_string(url));
                    window.push_notification("Pull request URL copied", cx);
                }
            }))
            .on_action(cx.listener(|_, _: &LightAppearance, _, cx| {
                set_appearance(crate::config::Appearance::Light, cx);
            }))
            .on_action(cx.listener(|_, _: &DarkAppearance, _, cx| {
                set_appearance(crate::config::Appearance::Dark, cx);
            }))
            .on_action(cx.listener(|_, _: &SystemAppearance, _, cx| {
                set_appearance(crate::config::Appearance::System, cx);
            }));
        let root = review_actions!(root, cx, {
            NextFile => |r, _, cx| r.move_file(1, cx),
            PreviousFile => |r, _, cx| r.move_file(-1, cx),
            NextChange => |r, _, cx| r.next_change(cx),
            PreviousChange => |r, _, cx| r.previous_change(cx),
            NextThread => |r, window, cx| r.step_comment(1, window, cx),
            PreviousThread => |r, window, cx| r.step_comment(-1, window, cx),
            ToggleViewed => |r, _, cx| r.toggle_viewed(cx),
            CommentOnSelection => |r, window, cx| r.comment_on_selection(window, cx),
            SplitMode => |r, _, cx| r.set_split(true, cx),
            UnifiedMode => |r, _, cx| r.set_split(false, cx),
            ToggleMarkdownPreview => |r, _, cx| r.toggle_markdown_preview(cx),
            ToggleWrap => |r, _, cx| r.toggle_wrap(cx),
            ToggleLineNumbers => |r, _, cx| r.toggle_line_numbers(cx),
            ExpandContext => |r, _, cx| r.expand_context(true, cx),
            CollapseContext => |r, _, cx| r.expand_context(false, cx),
            InlineWords => |r, _, cx| r.set_inline_unit(Some(DiffInlineUnit::Word), cx),
            InlineCharacters => |r, _, cx| r.set_inline_unit(Some(DiffInlineUnit::Character), cx),
            InlineLines => |r, _, cx| r.set_inline_unit(None, cx),
            ContextThree => |r, _, cx| r.set_context_lines(Some(3), cx),
            ContextTen => |r, _, cx| r.set_context_lines(Some(10), cx),
            ContextAll => |r, _, cx| r.set_context_lines(None, cx),
            ToggleRebased => |r, _, cx| r.toggle_rebased(cx),
            Find => |r, window, cx| r.open_search(window, cx),
            DiscardReview => |r, window, cx| r.discard_review(window, cx),
            NextCommit => |r, window, cx| r.step_commit(1, window, cx),
            PreviousCommit => |r, window, cx| r.step_commit(-1, window, cx),
            ToggleSinceLastVisit => |r, window, cx| r.toggle_since_last_visit(window, cx),
            ToggleHeader => |r, _, cx| r.toggle_header(cx),
            SubmitReview => |r, window, cx| r.open_submit_dialog(None, window, cx),
            SubmitApprove => |r, window, cx| r.open_submit_dialog(Some(ReviewVerdict::Approve), window, cx),
            SubmitRequestChanges => |r, window, cx| r.open_submit_dialog(Some(ReviewVerdict::RequestChanges), window, cx),
            MarkAllSeen => |r, _, cx| r.mark_all_seen(cx),
            OpenInBrowser => |r, _, cx| r.open_in_browser(cx),
            GoToDefinition => |r, window, cx| r.go_to_definition(window, cx),
            FindReferences => |r, window, cx| r.find_references(window, cx),
            ShowHover => |r, window, cx| r.show_hover(window, cx),
            StartLanguageServer => |r, _, cx| r.start_language_server(cx),
            ShowLanguageServerLog => |r, _, cx| r.show_language_server_log(cx),
            ClosePeek => |r, window, cx| r.close_peek(window, cx),
            Back => |r, window, cx| r.back(window, cx),
            FocusDiff => |r, window, cx| r.focus_diff(window, cx),
        });
        root.child(TitleBar::new().child(self.render_title(cx)))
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
                        .left(self.render_inbox_button(cx))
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
