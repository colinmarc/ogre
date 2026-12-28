use std::collections::HashMap;
use std::ops::Range;

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    diff::{DiffAnnotation, DiffLinePosition, DiffSpanHighlight},
    h_flex,
    input::{Input, InputEvent, InputState},
    text::{RangeHighlight, RenderedText, TextViewState},
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    Styled as _, Subscription, Window, div,
};

use super::comments::{shortcut_hint, shown_comments};
use super::review::Review;

/// Find in the diff on screen and in the comments drawn among its lines.
pub struct Search {
    input: Entity<InputState>,
    /// In the order the diff shows them: a line's matches, then those in
    /// the comments beneath it.
    matches: Vec<Match>,
    /// The comment bodies searched, which the matches in them refer to.
    comments: Vec<SearchedComment>,
    current: usize,
    /// The diff or its comments changed since they were searched.
    stale: bool,
    _subscription: Subscription,
}

#[derive(Clone)]
struct Match {
    place: Place,
    /// Bytes of the line, or of the comment's rendered text.
    span: Range<usize>,
}

#[derive(Clone)]
enum Place {
    Line(DiffLinePosition),
    /// An index into [`Search::comments`].
    Comment(usize),
}

struct SearchedComment {
    key: String,
    /// Where the diff draws it.
    annotation: DiffAnnotation,
    view: Entity<TextViewState>,
    /// The text as searched, to tell when the view shows another.
    text: RenderedText,
}

impl Search {
    /// Where the current match is among `matches`, found in `comments` by
    /// a search done again.
    fn current_among(&self, matches: &[Match], comments: &[SearchedComment]) -> Option<usize> {
        let current = self.matches.get(self.current)?;
        matches.iter().position(|found| {
            found.span == current.span
                && match (&found.place, &current.place) {
                    (Place::Line(a), Place::Line(b)) => a == b,
                    (Place::Comment(a), Place::Comment(b)) => {
                        comments[*a].key == self.comments[*b].key
                    }
                    _ => false,
                }
        })
    }

    /// Marks the matches in one comment, or in all of them.
    fn paint_comments(&self, only: Option<usize>, cx: &mut App) {
        let theme = gpui_kit::component::Theme::global(cx);
        let (current, other) = (theme.primary.opacity(0.7), theme.warning.opacity(0.3));
        let mut highlights: Vec<Vec<RangeHighlight>> = vec![Vec::new(); self.comments.len()];
        for (ix, found) in self.matches.iter().enumerate() {
            if let Place::Comment(comment) = found.place
                && only.is_none_or(|only| only == comment)
            {
                let background = if ix == self.current { current } else { other };
                highlights[comment].push(RangeHighlight::new(found.span.clone(), background));
            }
        }
        for (ix, (comment, highlights)) in self.comments.iter().zip(highlights).enumerate() {
            if only.is_some_and(|only| only != ix) {
                continue;
            }
            comment.view.update(cx, |view, cx| {
                // Ranges of a text the view no longer shows are turned
                // down, and found again once the search is redone.
                if highlights.is_empty() || view.set_range_highlights(highlights, cx).is_err() {
                    view.clear_range_highlights(cx);
                }
            });
        }
    }

    fn clear_comments(&self, cx: &mut App) {
        for comment in &self.comments {
            comment
                .view
                .update(cx, |view, cx| view.clear_range_highlights(cx));
        }
    }

    fn comment_of(&self, ix: usize) -> Option<usize> {
        match self.matches.get(ix)?.place {
            Place::Comment(comment) => Some(comment),
            Place::Line(_) => None,
        }
    }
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
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Find in diff and comments"));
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
            comments: Vec::new(),
            current: 0,
            stale: false,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = self.search.take() {
            search.clear_comments(cx);
            self.focus_diff(window, cx);
            cx.notify();
        }
    }

    /// Everything the query matches in the diff on screen and its comments.
    fn find(&self, query: &str, cx: &App) -> (Vec<Match>, Vec<SearchedComment>) {
        let mut matches = Vec::new();
        let mut searched = Vec::new();
        if query.is_empty() {
            return (matches, searched);
        }
        let shown = self.shown_commits();
        let comments = shown_comments(
            shown.as_ref(),
            &self.threads,
            &self.drafts,
            &self.notes,
            self.editor.as_ref().map(|editor| &editor.target),
        );
        let mut in_file: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut at_line: HashMap<&DiffLinePosition, Vec<usize>> = HashMap::new();
        for (ix, comment) in comments.iter().enumerate() {
            in_file
                .entry(comment.annotation.path().as_ref())
                .or_default()
                .push(ix);
            if let Some(position) = comment.annotation.position() {
                at_line.entry(position).or_default().push(ix);
            }
        }
        let mut spans = Vec::new();
        let mut done = vec![false; comments.len()];
        let mut search_comment = |ix: usize, matches: &mut Vec<Match>| {
            let mut spans = Vec::new();
            if std::mem::replace(&mut done[ix], true) {
                return;
            }
            let comment = &comments[ix];
            for (key, _) in &comment.bodies {
                let Some(view) = self.comment_bodies.view(key) else {
                    continue;
                };
                let text = view.read(cx).rendered_text();
                find_all(text.as_str(), query, &mut spans);
                let place = Place::Comment(searched.len());
                matches.extend(spans.drain(..).map(|span| Match {
                    place: place.clone(),
                    span,
                }));
                searched.push(SearchedComment {
                    key: key.clone(),
                    annotation: comment.annotation.clone(),
                    view: view.clone(),
                    text,
                });
            }
        };
        for file in self.diff.read(cx).files() {
            let here = in_file
                .get(file.path().as_ref())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            // Beneath the file's header.
            for &ix in here {
                if comments[ix].annotation.position().is_none() {
                    search_comment(ix, &mut matches);
                }
            }
            for (position, text) in file.source_lines() {
                find_all(text, query, &mut spans);
                matches.extend(spans.drain(..).map(|span| Match {
                    place: Place::Line(position.clone()),
                    span,
                }));
                if !here.is_empty()
                    && let Some(beneath) = at_line.get(&position)
                {
                    for &ix in beneath {
                        search_comment(ix, &mut matches);
                    }
                }
                if matches.len() >= MAX_MATCHES {
                    break;
                }
            }
            // On the old side of an unchanged line, which the lines above
            // gave only the new side of.
            for &ix in here {
                search_comment(ix, &mut matches);
            }
            if matches.len() >= MAX_MATCHES {
                matches.truncate(MAX_MATCHES);
                break;
            }
        }
        (matches, searched)
    }

    /// Searches for what is in the input, staying on the current match if
    /// asked to and it is still there.
    fn search_again(&mut self, keep_current: bool, cx: &mut Context<Self>) {
        let Some(search) = &self.search else {
            return;
        };
        let query = search.input.read(cx).value().to_string();
        let (matches, comments) = self.find(&query, cx);
        let Some(search) = &mut self.search else {
            return;
        };
        let current = if keep_current {
            search
                .current_among(&matches, &comments)
                .unwrap_or(search.current.min(matches.len().saturating_sub(1)))
        } else {
            0
        };
        search.clear_comments(cx);
        search.matches = matches;
        search.comments = comments;
        search.current = current;
        search.stale = false;
        search.paint_comments(None, cx);
    }

    pub(super) fn search_changed(&mut self, cx: &mut Context<Self>) {
        if self.search.is_none() {
            return;
        }
        self.sync_comments(cx);
        self.search_again(false, cx);
        self.reveal_search_match(cx);
    }

    /// The diff or its comments are no longer the ones searched.
    pub(super) fn search_is_stale(&mut self) {
        if let Some(search) = &mut self.search {
            search.stale = true;
        }
    }

    /// Called as the diff is drawn: searches what it now shows if that
    /// changed, without moving off the current match or scrolling to it.
    pub(super) fn search_shown_again(&mut self, changed: bool, cx: &mut Context<Self>) {
        if self
            .search
            .as_ref()
            .is_some_and(|search| search.stale || changed)
        {
            self.search_again(true, cx);
        }
    }

    /// A comment's Markdown view changed. A long comment is parsed in the
    /// background, so its text may only now be there to search.
    pub(super) fn comment_body_changed(
        &mut self,
        view: &Entity<TextViewState>,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = &mut self.search else {
            return;
        };
        let searched = search.comments.iter().find(|comment| comment.view == *view);
        if searched.is_some_and(|comment| comment.text != view.read(cx).rendered_text()) {
            search.stale = true;
            cx.notify();
        }
    }

    pub fn search_step(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        if search.matches.is_empty() {
            return;
        }
        let len = search.matches.len();
        let previous = search.current;
        search.current = (search.current as isize + direction).rem_euclid(len as isize) as usize;
        let (from, to) = (
            search.comment_of(previous),
            search.comment_of(search.current),
        );
        for comment in [from, to.filter(|_| to != from)].into_iter().flatten() {
            search.paint_comments(Some(comment), cx);
        }
        search.input.update(cx, |input, cx| input.focus(window, cx));
        self.reveal_search_match(cx);
    }

    fn reveal_search_match(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &self.search else {
            return;
        };
        match search.matches.get(search.current) {
            Some(Match {
                place: Place::Line(position),
                ..
            }) => {
                let position = position.clone();
                self.selected_file = Some(position.path().clone());
                self.diff.update(cx, |state, cx| {
                    state.set_file_collapsed(position.path(), false, cx);
                    state.scroll_to_line(position, cx);
                });
            }
            Some(Match {
                place: Place::Comment(ix),
                span,
            }) => {
                let comment = &search.comments[*ix];
                let annotation = comment.annotation.clone();
                self.selected_file = Some(annotation.path().clone());
                // The diff goes to the comment's line, and the comment then
                // brings the line of the match itself into view.
                self.diff.update(cx, |state, cx| {
                    state.set_file_collapsed(annotation.path(), false, cx);
                    match annotation.position() {
                        Some(position) => state.scroll_to_line(position.clone(), cx),
                        None => state.scroll_to_file(annotation.path(), cx),
                    }
                });
                let span = span.clone();
                comment.view.update(cx, |view, cx| {
                    let _ = view.reveal_range(span, cx);
                });
            }
            None => {}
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
            .filter_map(|(ix, found)| {
                let Place::Line(position) = &found.place else {
                    return None;
                };
                let background = if ix == search.current {
                    theme.primary.opacity(0.7)
                } else {
                    theme.warning.opacity(0.3)
                };
                Some(
                    DiffSpanHighlight::new(position.clone(), found.span.clone())
                        .with_background(background),
                )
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
