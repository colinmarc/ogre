use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _,
    diff::{
        DiffFile, DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffSpanHighlight,
        DiffState, DiffTextPosition,
    },
    text::TextView,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClickEvent, Context, CursorStyle, InteractiveElement as _,
    IntoElement, Modifiers, ParentElement as _, Pixels, Point, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, anchored, deferred, point, px,
};

use super::peek::Peek;
use super::review::{Review, ReviewEvent};
use crate::cache;
use crate::lsp::{LanguageServer, ServerStatus, Target, find_rust_analyzer, is_rust_workspace};
use crate::session::Loaded;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workspace {
    Head,
    Base,
}

enum CheckoutState {
    Idle,
    Downloading,
    Ready(PathBuf),
}

enum ServerState {
    Idle,
    Starting,
    Running(Arc<LanguageServer>),
    Failed(String),
}

struct Side {
    sha: String,
    checkout: CheckoutState,
    server: ServerState,
}

impl Side {
    fn new(sha: String) -> Self {
        Self {
            sha,
            checkout: CheckoutState::Idle,
            server: ServerState::Idle,
        }
    }
}

pub struct HoverPopover {
    markdown: SharedString,
    position: Point<Pixels>,
    word: (DiffLinePosition, Range<usize>),
}

pub struct LspView {
    binary: Option<PathBuf>,
    slug: String,
    head: Option<Side>,
    base: Option<Side>,
    hover: Option<HoverPopover>,
    hover_generation: usize,
    link: Option<(DiffLinePosition, Range<usize>)>,
    hovered_word: Option<(DiffLinePosition, Range<usize>)>,
    last_text: Option<DiffTextPosition>,
    announced_ready: bool,
    busy: bool,
    _poll: Task<()>,
}

impl Default for LspView {
    fn default() -> Self {
        Self {
            binary: None,
            slug: String::new(),
            head: None,
            base: None,
            hover: None,
            hover_generation: 0,
            link: None,
            hovered_word: None,
            last_text: None,
            announced_ready: false,
            busy: false,
            _poll: Task::ready(()),
        }
    }
}

const HOVER_DELAY: Duration = Duration::from_millis(350);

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
        let side = self.head.as_ref()?;
        Some(match (&side.checkout, &side.server) {
            (CheckoutState::Downloading, _) => "LSP: fetching sources…".into(),
            (_, ServerState::Starting) => "LSP: starting rust-analyzer…".into(),
            (_, ServerState::Failed(error)) => format!("LSP failed: {error}"),
            (_, ServerState::Running(server)) => match server.status() {
                ServerStatus::Starting => "LSP: starting…".into(),
                ServerStatus::Indexing(message) => {
                    format!("LSP: {}", crate::format::truncate(&message, 40))
                }
                ServerStatus::Ready => {
                    "rust-analyzer ready · hover for docs · ⌘-click to jump".into()
                }
                ServerStatus::Failed(error) => format!("LSP failed: {error}"),
            },
            (CheckoutState::Idle, ServerState::Idle) => return None,
            (CheckoutState::Ready(_), ServerState::Idle) => "LSP: sources ready".into(),
        })
    }

    pub fn head_changed(&mut self, loaded: &Arc<Loaded>, cx: &mut Context<Review>) {
        let settings = &cx.global::<super::Settings>().config.lsp;
        self.binary = settings.rust_analyzer.clone().or_else(find_rust_analyzer);
        let auto_start = settings.auto_start;
        self.slug = loaded.pull.reference.repo_slug();
        self.head = Some(Side::new(loaded.pull.head_sha.clone()));
        self.base = Some(Side::new(loaded.merge_base.clone()));
        self.hover = None;
        self.link = None;
        let has_rust = loaded.files.iter().any(|f| f.path.ends_with(".rs"));
        if auto_start && has_rust && self.binary.is_some() {
            let entity = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.ensure_server(Workspace::Head, cx);
                });
            });
        }
    }

    pub fn dismiss_hover(&mut self, cx: &mut Context<Review>) -> bool {
        if self.hover.take().is_some() {
            self.hover_generation += 1;
            cx.notify();
            return true;
        }
        false
    }

    pub fn span_highlights(&self) -> Vec<DiffSpanHighlight> {
        self.link
            .clone()
            .map(|(position, span)| {
                vec![
                    DiffSpanHighlight::new(position, span)
                        .with_background(gpui_kit::transparent_black())
                        .with_underline(),
                ]
            })
            .unwrap_or_default()
    }

    pub fn text_cursor(&self) -> Option<CursorStyle> {
        self.link.as_ref().map(|_| CursorStyle::PointingHand)
    }

    pub fn render_hover(&self, cx: &mut Context<Review>) -> Option<AnyElement> {
        let hover = self.hover.as_ref()?;
        let markdown = hover.markdown.clone();
        Some(
            deferred(
                anchored()
                    .position(hover.position + point(px(0.), px(18.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        v_flex()
                            .id("lsp-hover")
                            .w(gpui_kit::rems(38.))
                            .max_h(gpui_kit::rems(22.))
                            .overflow_y_scroll()
                            .p_3()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().popover)
                            .text_color(cx.theme().popover_foreground)
                            .shadow_lg()
                            .text_sm()
                            .child(
                                TextView::markdown("lsp-hover-markdown", markdown).selectable(true),
                            ),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn side_mut(&mut self, workspace: Workspace) -> Option<&mut Side> {
        match workspace {
            Workspace::Head => self.head.as_mut(),
            Workspace::Base => self.base.as_mut(),
        }
    }

    fn side(&self, workspace: Workspace) -> Option<&Side> {
        match workspace {
            Workspace::Head => self.head.as_ref(),
            Workspace::Base => self.base.as_ref(),
        }
    }

    fn server_ready(&self, workspace: Workspace) -> bool {
        self.running(workspace)
            .is_some_and(|server| !matches!(server.status(), ServerStatus::Failed(_)))
    }

    fn running(&self, workspace: Workspace) -> Option<Arc<LanguageServer>> {
        match &self.side(workspace)?.server {
            ServerState::Running(server) => Some(server.clone()),
            _ => None,
        }
    }
}

fn target_dir(slug: &str) -> PathBuf {
    cache::repo_dir("target", slug)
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

impl Review {
    pub fn start_language_server(&mut self, cx: &mut Context<Self>) {
        if self.lsp.binary.is_none() {
            self.lsp.binary = find_rust_analyzer();
        }
        if self.lsp.binary.is_none() {
            cx.emit(ReviewEvent::Notify(
                "rust-analyzer not found; install it with `rustup component add rust-analyzer`"
                    .into(),
            ));
            return;
        }
        self.ensure_server(Workspace::Head, cx);
    }

    fn ensure_server(
        &mut self,
        workspace: Workspace,
        cx: &mut Context<Self>,
    ) -> Option<Arc<LanguageServer>> {
        if let Some(server) = self.lsp.running(workspace) {
            return Some(server);
        }
        let Some(binary) = self.lsp.binary.clone() else {
            cx.emit(ReviewEvent::Status("rust-analyzer not found".into()));
            return None;
        };
        let slug = self.lsp.slug.clone();
        let client = self.client.clone();
        let side = self.lsp.side_mut(workspace)?;
        if matches!(side.checkout, CheckoutState::Downloading)
            || matches!(side.server, ServerState::Starting)
        {
            return None;
        }
        let sha = side.sha.clone();
        let root = match &side.checkout {
            CheckoutState::Ready(root) => Some(root.clone()),
            _ => None,
        };
        side.checkout = match root {
            Some(root) => CheckoutState::Ready(root),
            None => CheckoutState::Downloading,
        };
        side.server = ServerState::Starting;
        cx.notify();
        self.in_background(
            cx,
            move || {
                let root = cache::ensure_checkout(&client, &slug, &sha)?;
                if !is_rust_workspace(&root) {
                    anyhow::bail!("no Cargo.toml at the repository root");
                }
                let server = LanguageServer::start(&binary, &root, &target_dir(&slug))?;
                anyhow::Ok((root, server))
            },
            move |this, result, cx| {
                let Some(side) = this.lsp.side_mut(workspace) else {
                    return;
                };
                match result {
                    Ok((root, server)) => {
                        side.checkout = CheckoutState::Ready(root);
                        side.server = ServerState::Running(server);
                        this.poll_lsp_status(cx);
                    }
                    Err(error) => {
                        side.checkout = CheckoutState::Idle;
                        side.server = ServerState::Failed(format!("{error:#}"));
                        cx.emit(ReviewEvent::Notify(format!(
                            "Language server failed: {error:#}"
                        )));
                    }
                }
            },
        )
        .detach();
        None
    }

    fn poll_lsp_status(&mut self, cx: &mut Context<Self>) {
        self.lsp._poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                let done = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        let statuses = [Workspace::Head, Workspace::Base]
                            .into_iter()
                            .filter_map(|w| this.lsp.running(w))
                            .map(|s| s.status())
                            .collect::<Vec<_>>();
                        let head_ready = this
                            .lsp
                            .running(Workspace::Head)
                            .is_some_and(|s| s.status() == ServerStatus::Ready);
                        if head_ready && !this.lsp.announced_ready {
                            this.lsp.announced_ready = true;
                            cx.emit(ReviewEvent::Notify(
                                "rust-analyzer is ready: hover a symbol for docs, double-click or ⌘-click to jump to its definition".into(),
                            ));
                        }
                        statuses
                            .iter()
                            .all(|s| matches!(s, ServerStatus::Ready | ServerStatus::Failed(_)))
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        });
    }

    /// The query for the symbol at `position` and the server to send it to,
    /// starting that server if need be. `None` while it is not running yet.
    fn server_query(
        &mut self,
        position: &DiffTextPosition,
        cx: &mut Context<Self>,
    ) -> Option<(Arc<LanguageServer>, Query)> {
        let query = self.query_for(position, cx);
        let server = self.ensure_server(query.workspace, cx)?;
        Some((server, query))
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
        let previous_link = self.lsp.link.clone();
        let previous_word = self.lsp.hovered_word.clone();
        self.lsp.link = None;
        self.lsp.hovered_word = None;
        if let Some(position) = &position {
            let word = identifier_span(position.text(), position.offset())
                .map(|span| (position.position().clone(), span));
            if let Some(hover) = &self.lsp.hover
                && Some(&hover.word) != word.as_ref()
            {
                self.lsp.hover = None;
                self.lsp.hover_generation += 1;
            }
            if let Some(word) = word {
                if secondary {
                    self.lsp.link = Some(word.clone());
                }
                let changed = previous_word.as_ref() != Some(&word);
                self.lsp.hovered_word = Some(word);
                let workspace = self
                    .peek_workspace_for(position, cx)
                    .unwrap_or_else(|| workspace_for(position.position().side()));
                if changed && self.lsp.server_ready(workspace) {
                    self.schedule_hover(position.clone(), window, cx);
                }
            }
        } else if self.lsp.hover.is_some() {
            self.lsp.hover = None;
            self.lsp.hover_generation += 1;
        }
        self.lsp.last_text = position;
        if previous_link != self.lsp.link || previous_word != self.lsp.hovered_word {
            cx.notify();
        }
    }

    fn schedule_hover(
        &mut self,
        position: DiffTextPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lsp.hover_generation += 1;
        let generation = self.lsp.hover_generation;
        let mouse = window.mouse_position();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this.lsp.hover_generation != generation {
                    return;
                }
                let still_there = this.lsp.hovered_word.as_ref().is_some_and(|(line, span)| {
                    line == position.position() && span.contains(&position.offset())
                });
                if still_there {
                    this.request_hover(position, mouse, generation, cx);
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
        self.lsp.hover_generation += 1;
        let generation = self.lsp.hover_generation;
        let mouse = window.mouse_position();
        self.request_hover(position, mouse, generation, cx);
    }

    fn request_hover(
        &mut self,
        position: DiffTextPosition,
        mouse: Point<Pixels>,
        generation: usize,
        cx: &mut Context<Self>,
    ) {
        let Some((server, query)) = self.server_query(&position, cx) else {
            cx.emit(ReviewEvent::Status(
                "Language server is still starting…".into(),
            ));
            return;
        };
        let request = query.clone();
        self.in_background(
            cx,
            move || server.hover(&request.path, request.line, request.column, &request.text),
            move |this, result, cx| {
                if this.lsp.hover_generation != generation {
                    return;
                }
                match result {
                    Ok(Some(markdown)) => {
                        let span = identifier_span(&query.text, query.column)
                            .unwrap_or(query.column..query.column);
                        this.lsp.hover = Some(HoverPopover {
                            markdown: markdown.into(),
                            position: mouse,
                            word: (query.origin, span),
                        });
                    }
                    Ok(None) => {}
                    Err(error) => cx.emit(ReviewEvent::Status(format!("Hover failed: {error}"))),
                }
            },
        )
        .detach();
    }

    pub fn text_clicked(
        &mut self,
        position: DiffTextPosition,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !event.modifiers().secondary(cx) && event.click_count() < 2 {
            return false;
        }
        self.lsp.hover = None;
        self.lsp.hover_generation += 1;
        self.definition_at(position, window, cx);
        true
    }

    pub fn go_to_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.lsp.last_text.clone() {
            Some(position) => self.definition_at(position, window, cx),
            None => cx.emit(ReviewEvent::Notify("Point at a symbol first".into())),
        }
    }

    pub fn find_references(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(position) = self.lsp.last_text.clone() else {
            cx.emit(ReviewEvent::Notify("Point at a symbol first".into()));
            return;
        };
        let Some((server, query)) = self.server_query(&position, cx) else {
            cx.emit(ReviewEvent::Notify(
                "Language server is still starting".into(),
            ));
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
            cx.emit(ReviewEvent::Notify(
                "Language server is still starting".into(),
            ));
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
