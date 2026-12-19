use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffChangeIndicator, DiffHunkSeparator, DiffLineRange, DiffState},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, Entity, Focusable as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _,
};

use super::review::Review;
use super::*;

/// Code shown beneath the diff: a definition, or a list of references.
pub struct Peek {
    pub title: SharedString,
    pub diff: Entity<DiffState>,
    pub workspace: super::lsp_view::Workspace,
    /// The lines the peek was opened for.
    pub highlight: Option<DiffLineRange>,
}

/// How many earlier peeks can be gone back to.
const MAX_HISTORY: usize = 20;

/// What is being peeked at, and what was before it.
pub struct PeekStack<T> {
    current: Option<T>,
    history: Vec<T>,
}

impl<T> Default for PeekStack<T> {
    fn default() -> Self {
        Self {
            current: None,
            history: Vec::new(),
        }
    }
}

impl<T> PeekStack<T> {
    pub fn current(&self) -> Option<&T> {
        self.current.as_ref()
    }

    /// How many peeks `back` can return to.
    pub fn depth(&self) -> usize {
        self.history.len()
    }

    /// The peeks `back` can return to, oldest first.
    pub fn history(&self) -> &[T] {
        &self.history
    }

    /// Shows `peek`, keeping the one it replaces to go back to.
    pub fn show(&mut self, peek: T) {
        if let Some(previous) = self.current.replace(peek) {
            self.history.push(previous);
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
        }
    }

    /// Returns to the previous peek. False, and nothing is left showing, if
    /// there was none.
    pub fn back(&mut self) -> bool {
        self.current = self.history.pop();
        self.current.is_some()
    }

    pub fn close(&mut self) {
        self.current = None;
        self.history.clear();
    }
}

impl Review {
    pub fn close_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.peeks.close();
        self.focus_diff(window, cx);
        cx.notify();
    }

    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The peek being left takes its diff out of the window. If that diff
        // has focus, keys would stop reaching the app's bindings.
        let focused = self
            .peeks
            .current()
            .is_some_and(|peek| peek.diff.read(cx).focus_handle(cx).is_focused(window));
        if !self.peeks.back() {
            self.focus_diff(window, cx);
        } else if focused && let Some(peek) = self.peeks.current() {
            peek.diff.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn show_peek(&mut self, peek: Peek, cx: &mut Context<Self>) {
        self.peeks.show(peek);
        cx.notify();
    }

    pub(super) fn render_peek(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let peek = self.peeks.current()?;
        // A peek opened from inside another replaces the diff that was
        // clicked, which keeps focus but is no longer in the window. Keys
        // would stop reaching the app's bindings, so focus follows the peek.
        if self
            .peeks
            .history()
            .iter()
            .any(|earlier| earlier.diff.read(cx).focus_handle(cx).is_focused(window))
        {
            peek.diff.read(cx).focus_handle(cx).focus(window, cx);
        }
        let title = peek.title.clone();
        let history = self.peeks.depth();
        let multi_file = peek.diff.read(cx).files().len() > 1;
        let peek_decorations: Vec<gpui_kit::component::diff::DiffDecoration> = peek
            .highlight
            .clone()
            .map(|range| vec![gpui_kit::component::diff::DiffDecoration::new(range)])
            .unwrap_or_default();
        let hover_model = cx.entity().downgrade();
        let click_model = cx.entity().downgrade();
        Some(
            v_flex()
                .size_full()
                .min_h_0()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .h_8()
                        .flex_none()
                        .px_3()
                        .gap_2()
                        .bg(cx.theme().secondary)
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            Icon::new(gpui_kit::assets::IconName::Locate)
                                .small()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(div().text_xs().font_medium().child(title))
                        .child(div().flex_1())
                        .when(history > 0, |this| {
                            this.child(
                                Button::new("peek-back")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ArrowLeft)
                                    .label("Back")
                                    .tooltip_with_action("Back", &Back, Some(CONTEXT))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.back(window, cx)),
                                    ),
                            )
                        })
                        .child(
                            Button::new("peek-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .accessibility_label("Close peek")
                                .tooltip_with_action("Close", &ClosePeek, Some(CONTEXT))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.close_peek(window, cx)),
                                ),
                        ),
                )
                .child(
                    div().flex_1().min_h_0().child(
                        Diff::new(&peek.diff)
                            .line_number(true)
                            .soft_wrap(self.wrap)
                            .hunk_separator(DiffHunkSeparator::Simple)
                            .change_indicator(DiffChangeIndicator::Bars)
                            .header_visible(multi_file)
                            .decorations(peek_decorations)
                            .span_highlights(self.lsp.span_highlights(cx))
                            .when_some(self.lsp.text_cursor(), |this, cursor| {
                                this.text_cursor(cursor)
                            })
                            .on_text_hover(move |position, modifiers, window, cx| {
                                let position = position.cloned();
                                let _ = hover_model.update(cx, |this, cx| {
                                    this.text_hovered(position, modifiers, window, cx)
                                });
                            })
                            .on_text_click(move |position, event, window, cx| {
                                let position = position.clone();
                                click_model
                                    .update(cx, |this, cx| {
                                        this.text_clicked(position, event, window, cx)
                                    })
                                    .unwrap_or(false)
                            })
                            .size_full(),
                    ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peeks_go_back_in_the_order_they_were_opened() {
        let mut peeks = PeekStack::default();
        assert_eq!(peeks.current(), None);
        peeks.show("a");
        assert_eq!((peeks.current(), peeks.depth()), (Some(&"a"), 0));
        peeks.show("b");
        peeks.show("c");
        assert_eq!((peeks.current(), peeks.depth()), (Some(&"c"), 2));
        assert!(peeks.back());
        assert_eq!((peeks.current(), peeks.depth()), (Some(&"b"), 1));
        assert!(peeks.back());
        assert_eq!(peeks.current(), Some(&"a"));
    }

    #[test]
    fn going_back_past_the_first_peek_closes_it() {
        let mut peeks = PeekStack::default();
        peeks.show(1);
        assert!(!peeks.back());
        assert_eq!((peeks.current(), peeks.depth()), (None, 0));
        assert!(!peeks.back());
    }

    #[test]
    fn closing_forgets_the_history() {
        let mut peeks = PeekStack::default();
        peeks.show(1);
        peeks.show(2);
        peeks.close();
        assert_eq!((peeks.current(), peeks.depth()), (None, 0));
        peeks.show(3);
        assert!(!peeks.back());
    }

    #[test]
    fn history_is_bounded() {
        let mut peeks = PeekStack::default();
        for n in 0..=MAX_HISTORY + 5 {
            peeks.show(n);
        }
        assert_eq!(peeks.depth(), MAX_HISTORY);
        let mut seen = vec![*peeks.current().unwrap()];
        while peeks.back() {
            seen.push(*peeks.current().unwrap());
        }
        assert_eq!(seen.len(), MAX_HISTORY + 1);
        assert_eq!(seen.first(), Some(&(MAX_HISTORY + 5)));
        assert_eq!(seen.last(), Some(&5));
    }
}
