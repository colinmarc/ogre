use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    diff::{DiffInlineUnit, DiffMode},
    h_flex,
    menu::DropdownMenu as _,
    text::TextView,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _,
    Window, div, prelude::FluentBuilder as _,
};

use super::review::Review;
use super::*;
use crate::format::relative;
use crate::model::{PullState, ReviewDecision};
use gpui_kit::assets::IconName as Assets;

impl Review {
    pub fn render_header(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let loaded = self.loaded.clone()?;
        let pull = &loaded.pull;
        let muted = cx.theme().muted_foreground;
        // One state: what the reviews came to says more about an open pull
        // request than that it is open.
        let (state_label, state_icon, state_color) =
            match (pull.state, pull.draft, pull.review_decision) {
                (PullState::Merged, _, _) => ("Merged", Assets::GitMerge, cx.theme().info),
                (PullState::Closed, _, _) => {
                    ("Closed", Assets::GitPullRequestClosed, cx.theme().danger)
                }
                (_, true, _) => ("Draft", Assets::GitPullRequestDraft, muted),
                (_, _, ReviewDecision::Approved) => {
                    ("Approved", Assets::CircleCheck, cx.theme().success)
                }
                (_, _, ReviewDecision::ChangesRequested) => {
                    ("Changes requested", Assets::CircleX, cx.theme().danger)
                }
                (_, _, ReviewDecision::ReviewRequired | ReviewDecision::None) => {
                    ("Open", Assets::GitPullRequest, cx.theme().success)
                }
            };
        let pending = self.drafts.len();
        let body_visible = self.body_visible;
        let has_body = !pull.body.trim().is_empty();
        let title = pull.title.clone();
        let body = pull.body.clone();
        let labels: Vec<SharedString> = pull.labels.iter().map(|l| l.name.clone().into()).collect();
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
                                // Text boxes have no baseline to line up
                                // on, so the smaller one is lifted from
                                // the bottom by the difference.
                                .items_end()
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
                                        .pb(gpui_kit::px(2.))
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
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .font_medium()
                                .text_color(state_color)
                                .child(Icon::new(state_icon).xsmall())
                                .child(state_label),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1p5()
                                .child(super::comments::avatar(
                                    &pull.author,
                                    pull.author_avatar.as_deref(),
                                    cx,
                                ))
                                .child(
                                    div()
                                        .text_color(cx.theme().foreground)
                                        .child(pull.author.clone()),
                                ),
                        )
                        .child(
                            Button::new("toggle-body")
                                .ghost()
                                .xsmall()
                                .label(if body_visible {
                                    "Hide details"
                                } else {
                                    "Details"
                                })
                                .icon(if body_visible {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.body_visible = !this.body_visible;
                                    cx.notify();
                                })),
                        ),
                )
                .when(body_visible, |this| {
                    let row = |name: &'static str, value: AnyElement| {
                        h_flex()
                            .gap_3()
                            .min_w_0()
                            .items_start()
                            .child(div().flex_none().w_16().text_color(muted).child(name))
                            .child(value)
                    };
                    this.child(
                        v_flex()
                            .mt_1()
                            .gap_1()
                            .text_xs()
                            .child(row(
                                "Branch",
                                h_flex()
                                    .min_w_0()
                                    .flex_wrap()
                                    .gap_1()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(pull.head_ref.clone())
                                    .child(
                                        Icon::new(IconName::ArrowRight).xsmall().text_color(muted),
                                    )
                                    .child(pull.base_ref.clone())
                                    .into_any_element(),
                            ))
                            .child(row(
                                "Changes",
                                super::files::counts(pull.additions, pull.deletions, cx),
                            ))
                            .child(row(
                                "Updated",
                                div()
                                    .child(format!("{} ago", relative(pull.updated_at)))
                                    .into_any_element(),
                            ))
                            .when(!labels.is_empty(), |this| {
                                this.child(row(
                                    "Labels",
                                    h_flex()
                                        .min_w_0()
                                        .flex_wrap()
                                        .gap_1()
                                        .children(labels.into_iter().map(|label| {
                                            div()
                                                .flex_none()
                                                .max_w(gpui_kit::rems(12.))
                                                .truncate()
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(cx.theme().secondary)
                                                .child(label)
                                        }))
                                        .into_any_element(),
                                ))
                            }),
                    )
                })
                .when(body_visible && has_body, |this| {
                    this.child(
                        div()
                            // Flush with the rows above it, and set off
                            // from them by a line and not a box.
                            .mt_1p5()
                            .pt_2p5()
                            .pb_1()
                            .max_h(gpui_kit::rems(18.))
                            .overflow_hidden()
                            .border_t_1()
                            .border_color(cx.theme().border)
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
