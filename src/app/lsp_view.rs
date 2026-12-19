use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    diff::{
        DiffFile, DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffSpanHighlight,
        DiffState, DiffTextPosition,
    },
    h_flex,
    kbd::Kbd,
    text::{TextView, TextViewStyle},
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, CursorStyle, InteractiveElement as _,
    IntoElement, Modifiers, ParentElement as _, Pixels, Point, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, StyledText, Task, Window,
    anchored, deferred, div, point, prelude::FluentBuilder as _, px,
};

use super::hover_card::HoverContent;
use super::peek::Peek;
use super::review::{Review, ReviewEvent};
use super::servers::{Lookup, Servers};
use super::{CONTEXT, FindReferences, GoToDefinition};
use crate::lsp::{LanguageServer, ServerStatus, Target};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Workspace {
    Head,
    Base,
}

type Word = (DiffLinePosition, Range<usize>);

/// The hover card for one symbol.
pub struct HoverCard {
    content: Arc<HoverContent>,
    /// The symbol the card is about.
    word: Word,
    /// Where in that symbol the hover was asked for, for the card's actions.
    at: DiffTextPosition,
    place: Placement,
    key: HoverKey,
    server: Arc<LanguageServer>,
}

/// Whether two words share any of a line.
fn overlap(a: &Word, b: &Word) -> bool {
    a.0 == b.0 && a.1.start < b.1.end && b.1.start < a.1.end
}

/// Where the card goes: its left edge at the start of the symbol, just under
/// the line, or just over it near the bottom of the window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Placement {
    x: Pixels,
    y: Pixels,
    above: bool,
}

/// The pointer and the code font's metrics when a hover began. The diff
/// reports which character is under the pointer but not where it is drawn,
/// so the card's place is worked out from these.
#[derive(Clone, Copy, Debug)]
struct Pointer {
    position: Point<Pixels>,
    advance: Pixels,
    row_height: Pixels,
    viewport_height: Pixels,
}

impl Pointer {
    fn measure(window: &Window, cx: &App) -> Self {
        let font_size = window.rem_size() * (f32::from(cx.theme().mono_font_size) / 16.);
        let text_system = window.text_system();
        let font_id =
            text_system.resolve_font(&gpui_kit::font(cx.theme().mono_font_family.clone()));
        Self {
            position: window.mouse_position(),
            advance: text_system
                .em_advance(font_id, font_size)
                .unwrap_or(font_size * 0.6),
            row_height: font_size * 1.6,
            viewport_height: window.viewport_size().height,
        }
    }

    /// Places the card for the symbol at `span` of `text`, with the pointer
    /// over the character at `offset`.
    fn place(&self, text: &str, span: &Range<usize>, offset: usize) -> Placement {
        let before = text
            .get(span.start..offset.max(span.start))
            .map_or(0, |before| before.chars().count());
        let above = self.position.y > self.viewport_height * 0.62;
        let clearance = self.row_height * 0.7;
        Placement {
            x: self.position.x - self.advance * (before as f32 + 0.5),
            y: if above {
                self.position.y - clearance
            } else {
                self.position.y + clearance
            },
            above,
        }
    }
}

/// A symbol in a checkout: the line and where the symbol starts on it.
type HoverKey = (Workspace, PathBuf, u32, usize);

type CachedHover = Option<(Arc<HoverContent>, Range<usize>)>;

pub struct LspView {
    pub(super) servers: Servers,
    hover: Option<HoverCard>,
    /// Bumped whenever a hover in flight stops being wanted.
    hover_generation: usize,
    /// Hovers already answered, by symbol, while the servers are ready.
    hover_cache: HashMap<HoverKey, CachedHover>,
    reference_counts: HashMap<HoverKey, usize>,
    /// The documentation pages of symbols, for the ones that have one.
    docs_urls: HashMap<HoverKey, String>,
    /// The pointer is over the card itself.
    card_hovered: bool,
    /// The pointer left the card and its symbol; the card closes unless it
    /// comes back.
    dismiss_pending: bool,
    dismiss_generation: usize,
    /// Until when the next card shows quickly, as one was just up.
    warm_until: Option<Instant>,
    pointer: Option<Pointer>,
    link: Option<Word>,
    hovered_word: Option<Word>,
    last_text: Option<DiffTextPosition>,
    /// How many servers were ready at the last look.
    pub(super) ready_servers: usize,
    busy: bool,
    pub(super) _poll: Task<()>,
}

impl Default for LspView {
    fn default() -> Self {
        Self {
            servers: Servers::default(),
            hover: None,
            hover_generation: 0,
            hover_cache: HashMap::new(),
            reference_counts: HashMap::new(),
            docs_urls: HashMap::new(),
            card_hovered: false,
            dismiss_pending: false,
            dismiss_generation: 0,
            warm_until: None,
            pointer: None,
            link: None,
            hovered_word: None,
            last_text: None,
            ready_servers: 0,
            busy: false,
            _poll: Task::ready(()),
        }
    }
}

/// How long the pointer rests on a symbol before its card shows.
const HOVER_DELAY: Duration = Duration::from_millis(300);
/// The same, just after another card: reading down a line of symbols
/// shouldn't mean waiting on each.
const WARM_DELAY: Duration = Duration::from_millis(100);
const WARM_WINDOW: Duration = Duration::from_millis(700);
/// The server is asked this soon, ahead of the card showing, so the answer
/// is usually there by then. Long enough to skip symbols merely passed over.
const PREFETCH_DELAY: Duration = Duration::from_millis(40);
/// How long a card outlives the pointer leaving its symbol: time to reach
/// the card.
const DISMISS_GRACE: Duration = Duration::from_millis(250);

fn identifier_span(text: &str, offset: usize) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    if offset >= bytes.len() {
        return None;
    }
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80;
    if !is_ident(bytes[offset]) {
        return None;
    }
    let mut start = offset;
    while start > 0 && is_ident(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = offset;
    while end < bytes.len() && is_ident(bytes[end]) {
        end += 1;
    }
    Some(start..end)
}

impl LspView {
    pub fn status_text(&self) -> Option<String> {
        self.servers.status_text()
    }

    /// Forgets everything about the symbols of the previous commits.
    pub(super) fn reset(&mut self) {
        self.close_hover();
        self.forget_answers();
        self.ready_servers = 0;
        self.link = None;
    }

    fn forget_answers(&mut self) {
        self.hover_cache.clear();
        self.reference_counts.clear();
        self.docs_urls.clear();
    }

    pub fn dismiss_hover(&mut self, cx: &mut Context<Review>) -> bool {
        let open = self.hover.is_some();
        self.close_hover();
        if open {
            cx.notify();
        }
        open
    }

    fn close_hover(&mut self) {
        if self.hover.take().is_some() {
            self.warm_until = Some(Instant::now() + WARM_WINDOW);
        }
        self.hover_generation += 1;
        self.card_hovered = false;
        self.keep_hover();
    }

    /// Calls off a pending dismissal.
    fn keep_hover(&mut self) {
        self.dismiss_pending = false;
        self.dismiss_generation += 1;
    }

    fn warm(&self) -> bool {
        self.hover.is_some() || self.warm_until.is_some_and(|until| Instant::now() < until)
    }

    /// The symbol commands act on: the open card's, else the one under the
    /// pointer.
    fn subject(&self) -> Option<DiffTextPosition> {
        self.hover
            .as_ref()
            .map(|card| card.at.clone())
            .or_else(|| self.last_text.clone())
    }

    pub fn span_highlights(&self, cx: &App) -> Vec<DiffSpanHighlight> {
        let mut highlights = Vec::new();
        if let Some(card) = &self.hover {
            highlights.push(
                DiffSpanHighlight::new(card.word.0.clone(), card.word.1.clone())
                    .with_background(cx.theme().accent),
            );
        }
        if let Some((position, span)) = self.link.clone() {
            highlights.push(
                DiffSpanHighlight::new(position, span)
                    .with_background(gpui_kit::transparent_black())
                    .with_underline(),
            );
        }
        highlights
    }

    pub fn text_cursor(&self) -> Option<CursorStyle> {
        self.link.as_ref().map(|_| CursorStyle::PointingHand)
    }
}

fn workspace_for(side: DiffSide) -> Workspace {
    match side {
        DiffSide::Original => Workspace::Base,
        _ => Workspace::Head,
    }
}

#[derive(Clone)]
struct Query {
    workspace: Workspace,
    path: PathBuf,
    line: u32,
    column: usize,
    text: SharedString,
    origin: DiffLinePosition,
}

impl Query {
    /// The symbol asked about, as far as the line's text tells.
    fn key(&self) -> HoverKey {
        let start = identifier_span(&self.text, self.column).map_or(self.column, |span| span.start);
        (self.workspace, self.path.clone(), self.line, start)
    }

    fn card(
        &self,
        content: Arc<HoverContent>,
        span: Range<usize>,
        at: DiffTextPosition,
        pointer: &Pointer,
        server: Arc<LanguageServer>,
    ) -> HoverCard {
        HoverCard {
            content,
            place: pointer.place(&self.text, &span, self.column),
            word: (self.origin.clone(), span),
            at,
            key: self.key(),
            server,
        }
    }
}

impl Review {
    /// Answers given while a server was indexing are asked for again, and
    /// the symbol the pointer has been resting on gets its card.
    pub(super) fn servers_became_ready(&mut self, cx: &mut Context<Self>) {
        self.lsp.forget_answers();
        if self.lsp.hover.is_none()
            && self.lsp.hovered_word.is_some()
            && let Some(position) = self.lsp.last_text.clone()
        {
            self.begin_hover(position, HOVER_DELAY, cx);
        }
    }

    /// The query for the symbol at `position` and the server to send it to,
    /// starting that server if need be. Without one to ask, the user is told
    /// why.
    fn server_query(
        &mut self,
        position: &DiffTextPosition,
        cx: &mut Context<Self>,
    ) -> Option<(Arc<LanguageServer>, Query)> {
        let query = self.query_for(position, cx);
        match self.server_for(query.workspace, &query.path, cx) {
            Lookup::Ready(server) => Some((server, query)),
            lookup => {
                cx.emit(ReviewEvent::Notify(lookup.explanation()));
                None
            }
        }
    }

    fn query_for(&self, position: &DiffTextPosition, cx: &Context<Self>) -> Query {
        let line = position.position();
        let workspace = self
            .peek_workspace_for(position, cx)
            .unwrap_or_else(|| workspace_for(line.side()));
        let path = match workspace {
            Workspace::Base => self
                .files()
                .iter()
                .find(|f| f.path.as_str() == line.path().as_ref())
                .and_then(|f| f.previous_path.clone())
                .unwrap_or_else(|| line.path().to_string()),
            Workspace::Head => line.path().to_string(),
        };
        Query {
            workspace,
            path: PathBuf::from(path),
            line: line.line().saturating_sub(1) as u32,
            column: position.offset(),
            text: position.text().clone(),
            origin: line.clone(),
        }
    }

    pub fn text_hovered(
        &mut self,
        position: Option<DiffTextPosition>,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let secondary = modifiers.secondary(cx);
        let word = position.as_ref().and_then(|position| {
            identifier_span(position.text(), position.offset())
                .map(|span| (position.position().clone(), span))
        });
        let previous_link = self.lsp.link.take();
        let previous_word = std::mem::replace(&mut self.lsp.hovered_word, word.clone());
        if secondary {
            self.lsp.link = word.clone();
        }
        self.lsp.last_text = position.clone();
        let on_card_word = match (&self.lsp.hover, &word) {
            (Some(card), Some(word)) => overlap(&card.word, word),
            _ => false,
        };
        if on_card_word {
            self.lsp.keep_hover();
        } else if self.lsp.hover.is_some() {
            self.schedule_hover_dismissal(cx);
        }
        match (&word, position) {
            (Some(word), Some(position)) if !on_card_word => {
                let pressed = secondary && previous_link.is_none();
                if pressed || previous_word.as_ref() != Some(word) {
                    self.lsp.pointer = Some(Pointer::measure(window, cx));
                    let delay = if secondary {
                        Duration::ZERO
                    } else if self.lsp.warm() {
                        WARM_DELAY
                    } else {
                        HOVER_DELAY
                    };
                    self.begin_hover(position, delay, cx);
                }
            }
            (None, _) if previous_word.is_some() => self.lsp.hover_generation += 1,
            _ => {}
        }
        if previous_link != self.lsp.link || previous_word != self.lsp.hovered_word {
            cx.notify();
        }
    }

    /// Closes the card shortly, unless the pointer reaches it or returns to
    /// its symbol first.
    fn schedule_hover_dismissal(&mut self, cx: &mut Context<Self>) {
        if self.lsp.dismiss_pending || self.lsp.card_hovered {
            return;
        }
        self.lsp.dismiss_pending = true;
        self.lsp.dismiss_generation += 1;
        let generation = self.lsp.dismiss_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DISMISS_GRACE).await;
            let _ = this.update(cx, |this, cx| {
                if this.lsp.dismiss_generation == generation && !this.lsp.card_hovered {
                    this.lsp.dismiss_hover(cx);
                }
            });
        })
        .detach();
    }

    fn card_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.lsp.card_hovered = hovered;
        if hovered {
            // Symbols crossed on the way to the card don't replace it.
            self.lsp.keep_hover();
            self.lsp.hover_generation += 1;
        } else {
            self.schedule_hover_dismissal(cx);
        }
    }

    /// Works towards a card for the symbol at `position`, to show once
    /// `delay` has passed and the server has answered. Nothing happens while
    /// the server isn't running: the hover is begun again when it is ready.
    fn begin_hover(&mut self, position: DiffTextPosition, delay: Duration, cx: &mut Context<Self>) {
        self.lsp.hover_generation += 1;
        let generation = self.lsp.hover_generation;
        let query = self.query_for(&position, cx);
        let Some(pointer) = self.lsp.pointer else {
            return;
        };
        let Lookup::Ready(server) = self.server_for(query.workspace, &query.path, cx) else {
            return;
        };
        let show_at = Instant::now() + delay;
        if let Some(cached) = self.lsp.hover_cache.get(&query.key()).cloned() {
            if let Some((content, span)) = cached {
                let card = query.card(content, span, position, &pointer, server);
                self.present_hover(card, show_at, generation, cx);
            }
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(PREFETCH_DELAY.min(delay))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.lsp.hover_generation == generation {
                    this.request_hover(position, query, server, show_at, generation, cx);
                }
            });
        })
        .detach();
    }

    pub fn show_hover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(position) = self.lsp.last_text.clone() else {
            cx.emit(ReviewEvent::Notify("Point at a symbol first".into()));
            return;
        };
        if self.server_query(&position, cx).is_none() {
            return;
        }
        self.lsp.pointer = Some(Pointer::measure(window, cx));
        self.begin_hover(position, Duration::ZERO, cx);
    }

    fn request_hover(
        &mut self,
        position: DiffTextPosition,
        query: Query,
        server: Arc<LanguageServer>,
        show_at: Instant,
        generation: usize,
        cx: &mut Context<Self>,
    ) {
        let request = query.clone();
        let asked = server.clone();
        self.in_background(
            cx,
            move || asked.hover(&request.path, request.line, request.column, &request.text),
            move |this, result, cx| {
                let info = match result {
                    Ok(info) => info,
                    Err(error) => {
                        if this.lsp.hover_generation == generation {
                            cx.emit(ReviewEvent::Status(format!("Hover failed: {error}")));
                        }
                        return;
                    }
                };
                let language = crate::languages::language_id(&query.path);
                let found = info.map(|info| {
                    let span = info
                        .span
                        .or_else(|| identifier_span(&query.text, query.column))
                        .unwrap_or(query.column..query.column + 1);
                    let content = Arc::new(HoverContent::new(&info.markdown, language, cx));
                    (content, span)
                });
                // An answer from a server still indexing may yet improve, and
                // one with nothing to say may only not have started on it.
                if found.is_some() && server.status() == ServerStatus::Ready {
                    this.lsp.hover_cache.insert(query.key(), found.clone());
                }
                // The pointer is still where it was when this hover began:
                // moving on would have begun another.
                if this.lsp.hover_generation == generation
                    && let Some((content, span)) = found
                    && let Some(pointer) = this.lsp.pointer
                {
                    let card = query.card(content, span, position, &pointer, server);
                    this.present_hover(card, show_at, generation, cx);
                }
            },
        )
        .detach();
    }

    fn present_hover(
        &mut self,
        card: HoverCard,
        show_at: Instant,
        generation: usize,
        cx: &mut Context<Self>,
    ) {
        let wait = show_at.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            self.open_hover(card, cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                if this.lsp.hover_generation == generation {
                    this.open_hover(card, cx);
                }
            });
        })
        .detach();
    }

    fn open_hover(&mut self, card: HoverCard, cx: &mut Context<Self>) {
        let key = card.key.clone();
        let at = card.at.clone();
        self.lsp.hover = Some(card);
        self.lsp.card_hovered = false;
        self.lsp.keep_hover();
        cx.notify();
        let query = self.query_for(&at, cx);
        let Some(server) = self.lsp.hover.as_ref().map(|card| card.server.clone()) else {
            return;
        };
        if !self.lsp.reference_counts.contains_key(&key) {
            let (asked, query, key) = (server.clone(), query.clone(), key.clone());
            let server = server.clone();
            self.in_background(
                cx,
                move || asked.reference_count(&query.path, query.line, query.column, &query.text),
                move |this, result, _| {
                    if let Ok(count) = result
                        && server.status() == ServerStatus::Ready
                    {
                        this.lsp.reference_counts.insert(key, count);
                    }
                },
            )
            .detach();
        }
        if !self.lsp.docs_urls.contains_key(&key) {
            self.in_background(
                cx,
                move || server.external_docs(&query.path, query.line, query.column, &query.text),
                move |this, result, _| {
                    if let Ok(Some(url)) = result {
                        this.lsp.docs_urls.insert(key, url);
                    }
                },
            )
            .detach();
        }
    }

    pub(super) fn render_hover(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let card = self.lsp.hover.as_ref()?;
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        let code_size = gpui_kit::rems(f32::from(theme.mono_font_size) / 16.);
        let muted = theme.muted_foreground;
        let border = theme.border;
        let content = &card.content;
        let declaration = (!content.code.is_empty() || content.container.is_some()).then(|| {
            v_flex()
                .id("lsp-hover-code")
                .flex_none()
                .max_h(gpui_kit::rems(14.))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .gap_1()
                .font_family(mono)
                .when_some(content.container.clone(), |this, container| {
                    this.child(div().text_xs().text_color(muted).child(container))
                })
                .children(content.code.iter().map(|block| {
                    div()
                        .text_size(code_size)
                        .line_height(gpui_kit::relative(1.5))
                        .child(
                            StyledText::new(block.text.clone())
                                .with_highlights(block.highlights.clone()),
                        )
                }))
        });
        let docs = content.docs.clone().map(|docs| {
            div()
                .id("lsp-hover-docs")
                .min_h_0()
                .max_h(gpui_kit::rems(12.))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .text_sm()
                .when(declaration.is_some(), |this| {
                    this.border_t_1().border_color(border)
                })
                .child(
                    TextView::markdown("lsp-hover-markdown", docs)
                        .style(
                            TextViewStyle::default()
                                .paragraph_gap(gpui_kit::rems(0.5))
                                .heading_font_size(|_, base| base)
                                .code_block(
                                    StyleRefinement::default()
                                        .px_2()
                                        .py_1()
                                        .text_size(code_size),
                                ),
                        )
                        // Supplying actions, even none, drops the language label.
                        .code_block_actions(|_, _, _| gpui_kit::Empty)
                        .selectable(true),
                )
        });
        let references = match self.lsp.reference_counts.get(&card.key) {
            Some(1) => "1 reference".to_string(),
            Some(count) => format!("{count} references"),
            None => "References".to_string(),
        };
        let action = |id: &'static str, label: String, shortcut: Option<Kbd>| {
            Button::new(id)
                .ghost()
                .xsmall()
                .label(label)
                .when_some(shortcut, |this, shortcut| {
                    this.child(shortcut.appearance(false).text_color(muted))
                })
        };
        let footer = h_flex()
            .flex_none()
            .px_1p5()
            .py_1()
            .gap_1()
            .border_t_1()
            .border_color(border)
            .child(
                action(
                    "lsp-hover-definition",
                    "Definition".into(),
                    Kbd::binding_for_action(&GoToDefinition, Some(CONTEXT), window),
                )
                .on_click(cx.listener(|this, _, window, cx| this.go_to_definition(window, cx))),
            )
            .child(
                action(
                    "lsp-hover-references",
                    references,
                    Kbd::binding_for_action(&FindReferences, Some(CONTEXT), window),
                )
                .on_click(cx.listener(|this, _, window, cx| this.find_references(window, cx))),
            )
            .when_some(
                self.lsp
                    .docs_urls
                    .get(&card.key)
                    .or(content.link.as_ref())
                    .cloned(),
                |this, url| {
                    this.child(
                        Button::new("lsp-hover-docs-link")
                            .ghost()
                            .xsmall()
                            .label("Docs")
                            .icon(IconName::ExternalLink)
                            .tooltip(url.clone())
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                },
            );
        let place = card.place;
        Some(
            deferred(
                anchored()
                    .anchor(if place.above {
                        gpui_kit::Anchor::BottomLeft
                    } else {
                        gpui_kit::Anchor::TopLeft
                    })
                    .position(point(place.x, place.y))
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        v_flex()
                            .id("lsp-hover")
                            .occlude()
                            .min_w(gpui_kit::rems(16.))
                            .max_w(gpui_kit::rems(36.))
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(border)
                            .bg(theme.popover)
                            .text_color(theme.popover_foreground)
                            .shadow_lg()
                            .overflow_hidden()
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                this.card_hovered(*hovered, cx)
                            }))
                            .when_some(declaration, |this, declaration| this.child(declaration))
                            .when_some(docs, |this, docs| this.child(docs))
                            .child(footer),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    pub fn text_clicked(
        &mut self,
        position: DiffTextPosition,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !event.modifiers().secondary(cx) {
            return false;
        }
        self.lsp.close_hover();
        self.definition_at(position, window, cx);
        true
    }

    pub fn go_to_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.lsp.subject() {
            Some(position) => {
                self.lsp.close_hover();
                self.definition_at(position, window, cx)
            }
            None => cx.emit(ReviewEvent::Notify("Point at a symbol first".into())),
        }
    }

    pub fn find_references(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(position) = self.lsp.subject() else {
            cx.emit(ReviewEvent::Notify("Point at a symbol first".into()));
            return;
        };
        self.lsp.close_hover();
        let Some((server, query)) = self.server_query(&position, cx) else {
            return;
        };
        self.lsp.busy = true;
        cx.notify();
        let request = query.clone();
        self.in_background(
            cx,
            move || {
                let targets = server.references(
                    &request.path,
                    request.line,
                    request.column,
                    &request.text,
                )?;
                let files = references_files(&targets)?;
                anyhow::Ok((targets.len(), files))
            },
            move |this, result, cx| {
                this.lsp.busy = false;
                match result {
                    Ok((count, files)) if count > 0 => {
                        let word = identifier_span(&query.text, query.column)
                            .map(|span| query.text[span].to_string())
                            .unwrap_or_default();
                        let diff =
                            cx.new(|cx| DiffState::new(files, cx).with_mode(DiffMode::Unified));
                        this.show_peek(
                            Peek {
                                title: format!("{count} references to {word}").into(),
                                diff,
                                workspace: query.workspace,
                                highlight: None,
                            },
                            cx,
                        );
                    }
                    Ok(_) => cx.emit(ReviewEvent::Notify("No references found".into())),
                    Err(error) => {
                        cx.emit(ReviewEvent::Notify(format!("References failed: {error}")))
                    }
                }
            },
        )
        .detach();
    }

    fn peek_workspace_for(
        &self,
        position: &DiffTextPosition,
        cx: &Context<Self>,
    ) -> Option<Workspace> {
        let peek = self.peeks.current()?;
        let in_peek = peek
            .diff
            .read(cx)
            .files()
            .iter()
            .any(|f| f.path() == position.position().path());
        in_peek.then_some(peek.workspace)
    }

    fn definition_at(
        &mut self,
        position: DiffTextPosition,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((server, query)) = self.server_query(&position, cx) else {
            return;
        };
        self.lsp.busy = true;
        cx.notify();
        let workspace = query.workspace;
        self.in_background(
            cx,
            move || server.definition(&query.path, query.line, query.column, &query.text),
            move |this, result, cx| {
                this.lsp.busy = false;
                match result {
                    Ok(targets) if !targets.is_empty() => this.open_targets(workspace, targets, cx),
                    Ok(_) => cx.emit(ReviewEvent::Notify("No definition found".into())),
                    Err(error) => cx.emit(ReviewEvent::Notify(format!(
                        "Go to definition failed: {error}"
                    ))),
                }
            },
        )
        .detach();
    }

    fn open_targets(&mut self, workspace: Workspace, targets: Vec<Target>, cx: &mut Context<Self>) {
        let Some(target) = targets.first().cloned() else {
            return;
        };
        if targets.len() > 1 {
            match references_files(&targets) {
                Ok(files) => {
                    let diff = cx.new(|cx| DiffState::new(files, cx).with_mode(DiffMode::Unified));
                    self.show_peek(
                        Peek {
                            title: format!("{} definitions", targets.len()).into(),
                            diff,
                            workspace,
                            highlight: None,
                        },
                        cx,
                    );
                }
                Err(error) => cx.emit(ReviewEvent::Notify(format!("{error}"))),
            }
            return;
        }
        let text = match std::fs::read_to_string(&target.absolute) {
            Ok(text) => text,
            Err(error) => {
                cx.emit(ReviewEvent::Notify(format!(
                    "Couldn't read {}: {error}",
                    target.display_path()
                )));
                return;
            }
        };
        let path = SharedString::from(target.display_path());
        let file = DiffFile::unchanged(path.clone(), &text);
        let line = target.line;
        let end_line = target.end_line.max(line);
        let diff = cx.new(|cx| DiffState::new([file], cx).with_mode(DiffMode::Unified));
        diff.update(cx, |state, cx| {
            state.scroll_to_line(
                DiffLinePosition::new(path.clone(), DiffSide::Modified, line),
                cx,
            );
        });
        self.show_peek(
            Peek {
                title: format!("{path}:{line}").into(),
                diff,
                workspace,
                highlight: Some(DiffLineRange::new(
                    path.clone(),
                    DiffSide::Modified,
                    line,
                    end_line,
                )),
            },
            cx,
        );
    }
}

struct FileReferences {
    display: String,
    absolute: PathBuf,
    ranges: Vec<(usize, usize)>,
}

fn references_files(targets: &[Target]) -> anyhow::Result<Vec<DiffFile>> {
    let mut by_file: Vec<FileReferences> = Vec::new();
    for target in targets {
        let display = target.display_path();
        match by_file.iter_mut().find(|f| f.display == display) {
            Some(file) => file.ranges.push((target.line, target.end_line)),
            None => by_file.push(FileReferences {
                display,
                absolute: target.absolute.clone(),
                ranges: vec![(target.line, target.end_line)],
            }),
        }
    }
    let mut files = Vec::new();
    for FileReferences {
        display,
        absolute,
        mut ranges,
    } in by_file
    {
        let Ok(text) = std::fs::read_to_string(&absolute) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        ranges.sort();
        let mut parts: Vec<(usize, usize)> = Vec::new();
        for (start, end) in ranges {
            let start = start.saturating_sub(3).max(1);
            let end = (end + 3).min(lines.len());
            match parts.last_mut() {
                Some(last) if start <= last.1 + 1 => last.1 = last.1.max(end),
                _ => parts.push((start, end)),
            }
        }
        let excerpts: Vec<(usize, String)> = parts
            .into_iter()
            .map(|(start, end)| {
                let mut body = lines[start - 1..end].join("\n");
                body.push('\n');
                (start, body)
            })
            .collect();
        files.push(DiffFile::excerpts(
            display,
            excerpts.iter().map(|(start, body)| (*start, body.as_str())),
        ));
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_found_around_the_cursor() {
        let text = "let foo_bar = baz(1);";
        assert_eq!(identifier_span(text, 4), Some(4..11));
        assert_eq!(identifier_span(text, 10), Some(4..11));
        assert_eq!(identifier_span(text, 0), Some(0..3));
        assert_eq!(identifier_span(text, 14), Some(14..17));
        assert_eq!(identifier_span(text, 3), None);
        assert_eq!(identifier_span(text, 12), None);
        assert_eq!(identifier_span(text, text.len()), None);
        assert_eq!(identifier_span("", 0), None);
        assert_eq!(identifier_span("naïve()", 2), Some(0..6));
    }

    fn pointer(x: f32, y: f32) -> Pointer {
        Pointer {
            position: point(px(x), px(y)),
            advance: px(8.),
            row_height: px(20.),
            viewport_height: px(800.),
        }
    }

    #[test]
    fn the_card_starts_under_the_start_of_the_symbol() {
        // The pointer is over the `b` of `foo_bar`, four characters in.
        let place = pointer(200., 100.).place("let foo_bar = 1;", &(4..11), 8);
        assert_eq!(place.x, px(200. - 8. * 4.5));
        assert_eq!(place.y, px(114.));
        assert!(!place.above);
        // Characters are counted, not bytes.
        let place = pointer(200., 100.).place("let naïve_x = 1;", &(4..12), 11);
        assert_eq!(place.x, px(200. - 8. * 6.5));
    }

    #[test]
    fn the_card_goes_above_near_the_bottom_of_the_window() {
        let place = pointer(200., 700.).place("foo", &(0..3), 0);
        assert!(place.above);
        assert_eq!(place.y, px(686.));
        assert_eq!(place.x, px(196.));
    }

    #[test]
    fn words_overlap_when_they_share_part_of_a_line() {
        let line = DiffLinePosition::new("a.rs", DiffSide::Modified, 3);
        let card_word = (line.clone(), 4..11);
        let covers = |word: &Word| overlap(&card_word, word);
        assert!(covers(&(line.clone(), 4..11)));
        assert!(covers(&(line.clone(), 8..14)));
        assert!(!covers(&(line.clone(), 11..14)));
        assert!(!covers(&(
            DiffLinePosition::new("a.rs", DiffSide::Modified, 4),
            4..11
        )));
    }

    #[test]
    fn each_diff_side_maps_to_a_checkout() {
        assert_eq!(workspace_for(DiffSide::Original), Workspace::Base);
        assert_eq!(workspace_for(DiffSide::Modified), Workspace::Head);
    }

    #[test]
    fn references_are_grouped_by_file_with_merged_context() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("ogre-lsp-view-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let numbered = |prefix: &str| {
            (1..=30)
                .map(|n| format!("{prefix}{n}\n"))
                .collect::<String>()
        };
        std::fs::write(dir.join("a.rs"), numbered("a"))?;
        std::fs::write(dir.join("b.rs"), numbered("b"))?;
        let target = |name: &str, line: usize| Target {
            absolute: dir.join(name),
            relative: PathBuf::from(name),
            external: false,
            line,
            end_line: line,
        };
        let files = references_files(&[
            target("a.rs", 20),
            target("b.rs", 2),
            target("a.rs", 5),
            target("a.rs", 8),
            target("missing.rs", 1),
        ])?;
        std::fs::remove_dir_all(&dir)?;

        let paths: Vec<&str> = files.iter().map(|f| f.path().as_ref()).collect();
        assert_eq!(paths, ["a.rs", "b.rs"]);
        let (a_text, a_excerpt) = super::super::syntax::file_text(&files[0]);
        assert!(a_excerpt);
        let expected: String = (2..=11).chain(17..=23).map(|n| format!("a{n}\n")).collect();
        assert_eq!(a_text, expected);
        let (b_text, _) = super::super::syntax::file_text(&files[1]);
        let expected: String = (1..=5).map(|n| format!("b{n}\n")).collect();
        assert_eq!(b_text, expected);
        Ok(())
    }
}
