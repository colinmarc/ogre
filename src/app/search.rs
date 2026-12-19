use std::ops::Range;

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    diff::{DiffLinePosition, DiffSpanHighlight},
    h_flex,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Styled as _,
    Subscription, Window, div,
};

use super::comments::shortcut_hint;
use super::review::Review;

pub struct Search {
    input: Entity<InputState>,
    matches: Vec<(DiffLinePosition, Range<usize>)>,
    current: usize,
    _subscription: Subscription,
}

const MAX_MATCHES: usize = 5000;

fn find_all(haystack: &str, needle: &str, out: &mut Vec<Range<usize>>) {
    if needle.is_ascii() {
        let lower = haystack.to_ascii_lowercase();
        let needle = needle.to_ascii_lowercase();
        let mut from = 0;
        while let Some(ix) = lower[from..].find(&needle) {
            let start = from + ix;
            out.push(start..start + needle.len());
            from = start + needle.len().max(1);
        }
    } else {
        let mut from = 0;
        while let Some(ix) = haystack[from..].find(needle) {
            let start = from + ix;
            out.push(start..start + needle.len());
            from = start + needle.len();
        }
    }
}

impl Review {
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = &self.search {
            search.input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in diff"));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.search_changed(cx),
                InputEvent::PressEnter { shift, .. } => {
                    this.search_step(if *shift { -1 } else { 1 }, window, cx)
                }
                _ => {}
            });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.search = Some(Search {
            input,
            matches: Vec::new(),
            current: 0,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            self.focus_diff(window, cx);
            cx.notify();
        }
    }

    pub(super) fn search_changed(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &self.search else {
            return;
        };
        let query = search.input.read(cx).value().to_string();
        let mut matches = Vec::new();
        if !query.is_empty() {
            let mut spans = Vec::new();
            'files: for file in self.diff.read(cx).files() {
                for (position, text) in file.source_lines() {
                    spans.clear();
                    find_all(text, &query, &mut spans);
                    for span in spans.drain(..) {
                        matches.push((position.clone(), span));
                        if matches.len() >= MAX_MATCHES {
                            break 'files;
                        }
                    }
                }
            }
        }
        let Some(search) = &mut self.search else {
            return;
        };
        search.matches = matches;
        search.current = 0;
        self.reveal_search_match(cx);
    }

    pub fn search_step(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        if search.matches.is_empty() {
            return;
        }
        let len = search.matches.len();
        search.current = (search.current as isize + direction).rem_euclid(len as isize) as usize;
        search.input.update(cx, |input, cx| input.focus(window, cx));
        self.reveal_search_match(cx);
    }

    fn reveal_search_match(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &self.search else {
            return;
        };
        if let Some((position, _)) = search.matches.get(search.current).cloned() {
            self.selected_file = Some(position.path().clone());
            self.diff.update(cx, |state, cx| {
                state.set_file_collapsed(position.path(), false, cx);
                state.scroll_to_line(position, cx);
            });
        }
        cx.notify();
    }

    pub fn search_highlights(&self, cx: &Context<Self>) -> Vec<DiffSpanHighlight> {
        let Some(search) = &self.search else {
            return Vec::new();
        };
        let theme = cx.theme();
        search
            .matches
            .iter()
            .enumerate()
            .map(|(ix, (position, span))| {
                let background = if ix == search.current {
                    theme.primary.opacity(0.7)
                } else {
                    theme.warning.opacity(0.3)
                };
                DiffSpanHighlight::new(position.clone(), span.clone()).with_background(background)
            })
            .collect()
    }

    pub fn render_search_bar(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let search = self.search.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let empty = search.input.read(cx).value().is_empty();
        let status = if empty {
            String::new()
        } else if search.matches.is_empty() {
            "No matches".to_string()
        } else {
            format!(
                "{} of {}{}",
                search.current + 1,
                search.matches.len(),
                if search.matches.len() >= MAX_MATCHES {
                    "+"
                } else {
                    ""
                }
            )
        };
        Some(
            h_flex()
                .h_9()
                .flex_none()
                .px_3()
                .gap_2()
                .text_sm()
                .bg(cx.theme().sidebar)
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div().w(gpui_kit::rems(22.)).child(
                        Input::new(&search.input)
                            .small()
                            .prefix(gpui_kit::component::Icon::new(IconName::Search).xsmall()),
                    ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(if search.matches.is_empty() && !empty {
                            cx.theme().danger
                        } else {
                            muted
                        })
                        .child(status),
                )
                .child(
                    Button::new("search-previous")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronUp)
                        .accessibility_label("Previous match")
                        .tooltip(format!("Previous match {}", shortcut_hint("shift-enter")))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.search_step(-1, window, cx)),
                        ),
                )
                .child(
                    Button::new("search-next")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronDown)
                        .accessibility_label("Next match")
                        .tooltip(format!("Next match {}", shortcut_hint("enter")))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.search_step(1, window, cx)),
                        ),
                )
                .child(div().flex_1())
                .child(
                    Button::new("search-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label("Close search")
                        .tooltip(format!("Close search {}", shortcut_hint("escape")))
                        .on_click(cx.listener(|this, _, window, cx| this.close_search(window, cx))),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(haystack: &str, needle: &str) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        find_all(haystack, needle, &mut out);
        out
    }

    #[test]
    fn ascii_search_ignores_case() {
        assert_eq!(found("Foo foo FOO", "foo"), vec![0..3, 4..7, 8..11]);
        assert_eq!(found("Foo", "FOO"), vec![0..3]);
        assert!(found("bar", "foo").is_empty());
    }

    #[test]
    fn matches_do_not_overlap() {
        assert_eq!(found("aaaa", "aa"), vec![0..2, 2..4]);
    }

    #[test]
    fn offsets_are_bytes_into_the_original_line() {
        assert_eq!(found("naïve Naïve", "ve"), vec![4..6, 11..13]);
        assert_eq!(found("naïve Naïve", "ï"), vec![2..4, 9..11]);
        assert!(found("naïve", "Ï").is_empty());
    }

    #[test]
    fn results_are_appended() {
        let mut out = found("xx", "x");
        find_all("abc", "b", &mut out);
        assert_eq!(out, vec![0..1, 1..2, 1..2]);
    }
}
