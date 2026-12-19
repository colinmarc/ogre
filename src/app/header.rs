use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    diff::{DiffInlineUnit, DiffMode},
    h_flex,
    menu::DropdownMenu as _,
    text::TextView,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, Context, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};

use super::format::relative;
use super::review::Review;
use super::*;
use crate::model::{PullState, ReviewDecision};
use crate::session::Revision;

impl Review {
    pub fn render_header(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let loaded = self.loaded.clone()?;
        let pull = &loaded.pull;
        let muted = cx.theme().muted_foreground;
        let whats_new = loaded.whats_new();
        let (state_label, state_color) = match (pull.state, pull.draft) {
            (PullState::Merged, _) => ("Merged", cx.theme().info),
            (PullState::Closed, _) => ("Closed", cx.theme().danger),
            (_, true) => ("Draft", muted),
            _ => ("Open", cx.theme().success),
        };
        let decision = match pull.review_decision {
            ReviewDecision::Approved => Some(("Approved", cx.theme().success)),
            ReviewDecision::ChangesRequested => Some(("Changes requested", cx.theme().danger)),
            ReviewDecision::ReviewRequired => Some(("Review required", cx.theme().warning)),
            ReviewDecision::None => None,
        };
        let pending = self.drafts.len();
        let body_visible = self.body_visible;
        let has_body = !pull.body.trim().is_empty();
        let title = pull.title.clone();
        let body = pull.body.clone();
        let labels: Vec<SharedString> = pull.labels.iter().map(|l| l.name.clone().into()).collect();
        let since_changed = self.since.as_ref().map(|s| s.files.len()).unwrap_or(0);
        let showing_since = matches!(self.revision, Some(Revision::SinceLastVisit { .. }));
        let _ = window;
        Some(
            v_flex()
                .flex_none()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().sidebar)
                .px_5()
                .pt_3()
                .pb_2p5()
                .gap_1p5()
                .child(
                    h_flex()
                        .gap_3()
                        .min_w_0()
                        .items_center()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .items_baseline()
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_lg()
                                        .font_semibold()
                                        .truncate()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_sm()
                                        .text_color(muted)
                                        .child(format!("#{}", pull.reference.number)),
                                ),
                        )
                        .child(self.render_toolbar(pending, cx)),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .min_w_0()
                        .flex_wrap()
                        .text_xs()
                        .text_color(muted)
                        .child(status_dot(state_label, state_color))
                        .when_some(decision, |this, (label, color)| this.child(status_dot(label, color)))
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1p5()
                                .child(super::comments::avatar(&pull.author, pull.author_avatar.as_deref(), cx))
                                .child(div().text_color(cx.theme().foreground).child(pull.author.clone())),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(pull.head_ref.clone())
                                .child(Icon::new(IconName::ArrowRight).xsmall())
                                .child(pull.base_ref.clone()),
                        )
                        .child(div().flex_none().child(format!(
                            "{} commit{}",
                            pull.commits.len(),
                            if pull.commits.len() == 1 { "" } else { "s" }
                        )))
                        .child(super::files::counts(pull.additions, pull.deletions, cx))
                        .child(div().flex_none().child(format!("updated {} ago", relative(pull.updated_at))))
                        .children(labels.into_iter().take(4).map(|label| {
                            div()
                                .flex_none()
                                .max_w(gpui_kit::rems(8.))
                                .truncate()
                                .px_1p5()
                                .rounded_sm()
                                .bg(cx.theme().secondary)
                                .child(label)
                        }))
                        .when(has_body, |this| {
                            this.child(
                                Button::new("toggle-body")
                                    .ghost()
                                    .xsmall()
                                    .label(if body_visible { "Hide description" } else { "Description" })
                                    .icon(if body_visible {
                                        IconName::ChevronUp
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.body_visible = !this.body_visible;
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_2()
                                .when(since_changed > 0, |this| {
                                    this.child(
                                        chip(
                                            "toggle-since",
                                            Icon::new(gpui_kit::assets::IconName::GitCompareArrows),
                                            if showing_since {
                                                "Only changes since your last visit".to_string()
                                            } else {
                                                format!(
                                                    "{since_changed} file{} changed since your last visit",
                                                    if since_changed == 1 { "" } else { "s" }
                                                )
                                            },
                                            showing_since,
                                            cx,
                                        )
                                        .tooltip(|window, cx| {
                                            Tooltip::new("Toggle between the full diff and only what changed since your last visit (shift-d)")
                                                .build(window, cx)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.toggle_since_last_visit(window, cx)
                                        })),
                                    )
                                })
                                .when(!whats_new.is_empty(), |this| {
                                    let summary = format!("{} · click to jump to it", whats_new.summary());
                                    this.child(
                                        chip(
                                            "whats-new",
                                            Icon::new(gpui_kit::assets::IconName::Sparkles),
                                            whats_new.compact(),
                                            false,
                                            cx,
                                        )
                                        .max_w(gpui_kit::rems(20.))
                                        .tooltip(move |window, cx| Tooltip::new(summary.clone()).build(window, cx))
                                        .on_click(cx.listener(|this, _, _, cx| this.jump_to_whats_new(cx))),
                                    )
                                    .child(
                                        Button::new("mark-seen")
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(gpui_kit::assets::IconName::CheckCheck))
                                            .accessibility_label("Mark as seen")
                                            .tooltip_with_action("Mark everything as seen", &MarkAllSeen, Some(CONTEXT))
                                            .on_click(cx.listener(|this, _, _, cx| this.mark_all_seen(cx))),
                                    )
                                }),
                        ),
                )
                .when(body_visible && has_body, |this| {
                    this.child(
                        div()
                            .mt_1()
                            .p_4()
                            .max_h(gpui_kit::rems(18.))
                            .overflow_hidden()
                            .rounded(cx.theme().radius_lg)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().background)
                            .text_sm()
                            .child(TextView::markdown("pull-body", body).selectable(true)),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_toolbar(&self, pending: usize, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.diff.read(cx).mode();
        let inline = self.diff.read(cx).inline_unit();
        let context = self.diff.read(cx).context_lines();
        let (wrap, numbers) = (self.wrap, self.line_numbers);
        let dark = cx.theme().is_dark();
        h_flex()
            .flex_none()
            .gap_0p5()
            .child(
                Button::new("prev-change")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowUp)
                    .accessibility_label("Previous change")
                    .tooltip_with_action("Previous change", &PreviousChange, Some(CONTEXT))
                    .on_click(cx.listener(|this, _, _, cx| this.previous_change(cx))),
            )
            .child(
                Button::new("next-change")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowDown)
                    .accessibility_label("Next change")
                    .tooltip_with_action("Next change", &NextChange, Some(CONTEXT))
                    .on_click(cx.listener(|this, _, _, cx| this.next_change(cx))),
            )
            .child(
                Button::new("diff-options")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Settings2)
                    .accessibility_label("Diff options")
                    .tooltip("Diff options")
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
                        menu.menu_with_check("Split", mode == DiffMode::Split, Box::new(SplitMode))
                            .menu_with_check(
                                "Unified",
                                mode == DiffMode::Unified,
                                Box::new(UnifiedMode),
                            )
                            .separator()
                            .menu_with_check("Wrap long lines", wrap, Box::new(ToggleWrap))
                            .menu_with_check("Line numbers", numbers, Box::new(ToggleLineNumbers))
                            .separator()
                            .submenu("Inline changes", window, cx, move |menu, _, _| {
                                menu.menu_with_check(
                                    "Words",
                                    inline == Some(DiffInlineUnit::Word),
                                    Box::new(InlineWords),
                                )
                                .menu_with_check(
                                    "Characters",
                                    inline == Some(DiffInlineUnit::Character),
                                    Box::new(InlineCharacters),
                                )
                                .menu_with_check(
                                    "Whole lines",
                                    inline.is_none(),
                                    Box::new(InlineLines),
                                )
                            })
                            .submenu("Context", window, cx, move |menu, _, _| {
                                menu.menu_with_check(
                                    "3 lines",
                                    context == Some(3),
                                    Box::new(ContextThree),
                                )
                                .menu_with_check(
                                    "10 lines",
                                    context == Some(10),
                                    Box::new(ContextTen),
                                )
                                .menu_with_check(
                                    "Whole files",
                                    context.is_none(),
                                    Box::new(ContextAll),
                                )
                                .separator()
                                .menu("Expand unchanged lines", Box::new(ExpandContext))
                                .menu("Collapse unchanged lines", Box::new(CollapseContext))
                            })
                            .separator()
                            .submenu("Appearance", window, cx, move |menu, _, _| {
                                menu.menu_with_check("Light", !dark, Box::new(LightAppearance))
                                    .menu_with_check("Dark", dark, Box::new(DarkAppearance))
                                    .menu("Follow system", Box::new(SystemAppearance))
                            })
                    }),
            )
            .child(
                Button::new("open-browser")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .accessibility_label("Open on GitHub")
                    .tooltip_with_action("Open on GitHub", &OpenInBrowser, Some(CONTEXT))
                    .on_click(cx.listener(|this, _, _, cx| this.open_in_browser(cx))),
            )
            .child(div().w_2())
            .child(
                Button::new("submit-review")
                    .primary()
                    .small()
                    .label(if pending > 0 {
                        format!("Submit review · {pending}")
                    } else {
                        "Review".to_string()
                    })
                    .tooltip_with_action("Submit review", &SubmitReview, Some(CONTEXT))
                    .on_click(
                        cx.listener(|this, _, window, cx| {
                            this.open_submit_dialog(None, window, cx)
                        }),
                    ),
            )
            .into_any_element()
    }
}

fn status_dot(label: &'static str, color: Hsla) -> AnyElement {
    h_flex()
        .flex_none()
        .gap_1p5()
        .child(div().size_2().rounded_full().bg(color))
        .child(div().text_color(color).child(label))
        .into_any_element()
}

fn chip(
    id: &'static str,
    icon: Icon,
    label: String,
    active: bool,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let accent = cx.theme().primary;
    h_flex()
        .id(id)
        .flex_none()
        .gap_1p5()
        .h_6()
        .px_2()
        .rounded_full()
        .cursor_pointer()
        .overflow_hidden()
        .text_xs()
        .font_medium()
        .map(|this| {
            if active {
                this.bg(accent).text_color(cx.theme().primary_foreground)
            } else {
                this.bg(accent.opacity(0.14)).text_color(accent)
            }
        })
        .hover(|this| this.bg(if active { accent } else { accent.opacity(0.22) }))
        .child(icon.xsmall())
        .child(div().min_w_0().truncate().child(label))
}
