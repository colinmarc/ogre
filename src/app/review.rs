use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    diff::{
        Diff, DiffAnnotation, DiffChangeIndicator, DiffEvent, DiffFile, DiffHoverHighlight,
        DiffHunkSeparator, DiffInlineUnit, DiffLinePosition, DiffLineRange, DiffMode, DiffSide,
        DiffState,
    },
    h_flex,
    resizable::{resizable_panel, v_resizable},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _,
    IntoElement, ParentElement as _, Render, ScrollHandle, ScrollStrategy, SharedString,
    Styled as _, Subscription, Task, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _,
};

use super::comments::{AnnotationModel, CommentEditor, EditorTarget};
use super::lsp_view::LspView;
use super::*;
use crate::github::Client;
use crate::model::{ChangedFile, DraftComment, PullRef, Side, Thread};
use crate::session::{self, FileSources, Loaded, Revision, RevisionDiff};
use crate::store::Store;

pub enum ReviewEvent {
    ShowConversation,
    Status(String),
    Notify(String),
    Title(String),
    Changed,
    CloseDialog,
}

pub struct Peek {
    pub title: SharedString,
    pub diff: Entity<DiffState>,
    pub workspace: super::lsp_view::Workspace,
}

pub struct Review {
    pub(super) client: Client,
    pub(super) store: Store,
    pub(super) reference: PullRef,
    pub(super) loaded: Option<Arc<Loaded>>,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    pub(super) diff: Entity<DiffState>,
    pub(super) full_context: bool,
    pub(super) sources: Arc<Vec<FileSources>>,
    pub(super) since: Option<Arc<RevisionDiff>>,
    pub(super) since_loading: bool,
    pub(super) revision: Option<Revision>,
    pub(super) revision_files: Arc<Vec<ChangedFile>>,
    pub(super) revision_diff: Option<Arc<RevisionDiff>>,
    pub(super) show_rebased: bool,
    pub(super) revision_loading: bool,
    pub(super) revision_cache: HashMap<(String, String), Arc<RevisionDiff>>,
    pub(super) revision_inflight: HashSet<(String, String)>,
    pub(super) commits_focus: FocusHandle,
    pub(super) search: Option<super::search::Search>,
    pub(super) expanded_activity: HashSet<u64>,
    pub(super) conversation_jump: Option<usize>,
    pub(super) threads: Arc<Vec<Thread>>,
    pub(super) drafts: Arc<Vec<DraftComment>>,
    pub(super) viewed: HashMap<String, String>,
    pub(super) editor: Option<CommentEditor>,
    pub(super) busy_threads: Arc<std::collections::HashSet<String>>,
    pub(super) selected_file: Option<SharedString>,
    pub(super) hovered_line: Option<DiffLinePosition>,
    pub(super) files_focus: FocusHandle,
    pub(super) files_scroll: UniformListScrollHandle,
    pub(super) conversation_scroll: ScrollHandle,
    pub(super) wrap: bool,
    pub(super) line_numbers: bool,
    pub(super) header_visible: bool,
    pub(super) body_visible: bool,
    pub(super) thread_cursor: Option<usize>,
    pub(super) lsp: LspView,
    pub(super) peek: Option<Peek>,
    pub(super) peek_history: Vec<Peek>,
    pub(super) peek_highlight: Option<DiffLineRange>,
    pub(super) generation: usize,
    pub(super) submitting: bool,
    pub(super) submit_dialog: Option<Entity<super::submit::SubmitDialog>>,
    pub(super) submit_subscription: Option<Subscription>,
    /// The files as parsed, before language overrides are applied.
    pub(super) base_files: Vec<DiffFile>,
    /// Highlighting languages the user picked, by path.
    pub(super) language_overrides: HashMap<String, SharedString>,
    /// Markdown files shown rendered in place of their code. A previewed
    /// file is collapsed in the diff, with the rendered text beneath its
    /// header; expanding it ends the preview.
    pub(super) markdown_previews: HashSet<SharedString>,
    _load_task: Task<()>,
    _sources_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReviewEvent> for Review {}

pub(super) fn diff_side(side: Side) -> DiffSide {
    match side {
        Side::Left => DiffSide::Original,
        Side::Right => DiffSide::Modified,
    }
}

pub(super) fn model_side(side: DiffSide) -> Side {
    match side {
        DiffSide::Original => Side::Left,
        DiffSide::Modified => Side::Right,
    }
}

impl Review {
    pub fn new(
        client: Client,
        store: Store,
        reference: PullRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = &cx.global::<super::Settings>().config;
        let layout = store.diff_layout().unwrap_or_else(|error| {
            log::warn!("loading diff layout failed: {error:#}");
            None
        });
        let mode = match layout.unwrap_or(settings.diff) {
            crate::config::DiffLayout::Split => DiffMode::Split,
            crate::config::DiffLayout::Unified => DiffMode::Unified,
        };
        let wrap = settings.wrap;
        let diff = cx.new(|cx| {
            DiffState::new([], cx)
                .with_mode(mode)
                .with_context_lines(Some(3))
                .with_expansion_lines(25)
        });
        let files_focus = cx.focus_handle().tab_stop(true);
        let commits_focus = cx.focus_handle().tab_stop(true);
        let subscriptions = vec![
            cx.on_focus(&files_focus, window, |_, _, cx| cx.notify()),
            cx.on_blur(&files_focus, window, |_, _, cx| cx.notify()),
            cx.on_focus(&commits_focus, window, |_, _, cx| cx.notify()),
            cx.on_blur(&commits_focus, window, |_, _, cx| cx.notify()),
            cx.observe(&diff, |this, _, cx| this.diff_changed(cx)),
            cx.subscribe(&diff, |this, _, event: &DiffEvent, cx| {
                if let DiffEvent::SelectionChanged(Some(range)) = event {
                    this.selected_file = Some(range.path().clone());
                    cx.notify();
                }
            }),
        ];
        let mut this = Self {
            client,
            store,
            reference,
            loaded: None,
            loading: false,
            error: None,
            diff,
            full_context: false,
            sources: Arc::default(),
            since: None,
            since_loading: false,
            revision: None,
            revision_files: Arc::default(),
            revision_diff: None,
            show_rebased: false,
            revision_loading: false,
            revision_cache: HashMap::new(),
            revision_inflight: HashSet::new(),
            commits_focus,
            search: None,
            expanded_activity: HashSet::new(),
            conversation_jump: None,
            threads: Arc::default(),
            drafts: Arc::default(),
            viewed: HashMap::new(),
            editor: None,
            busy_threads: Arc::default(),
            selected_file: None,
            hovered_line: None,
            files_focus,
            files_scroll: UniformListScrollHandle::new(),
            conversation_scroll: ScrollHandle::new(),
            wrap,
            line_numbers: true,
            header_visible: true,
            body_visible: false,
            thread_cursor: None,
            lsp: LspView::default(),
            peek: None,
            peek_history: Vec::new(),
            peek_highlight: None,
            generation: 0,
            submitting: false,
            submit_dialog: None,
            submit_subscription: None,
            base_files: Vec::new(),
            language_overrides: HashMap::new(),
            markdown_previews: HashSet::new(),
            _load_task: Task::ready(()),
            _sources_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.refresh(cx);
        this
    }

    pub fn reference(&self) -> &PullRef {
        &self.reference
    }

    pub fn title(&self) -> SharedString {
        self.loaded
            .as_ref()
            .map(|loaded| loaded.pull.title.clone().into())
            .unwrap_or_else(|| "Loading…".into())
    }

    pub fn url(&self) -> String {
        self.loaded
            .as_ref()
            .map(|loaded| loaded.pull.url.clone())
            .unwrap_or_else(|| {
                format!(
                    "https://github.com/{}/{}/pull/{}",
                    self.reference.owner, self.reference.repo, self.reference.number
                )
            })
    }

    pub fn files(&self) -> &[ChangedFile] {
        if self.revision.is_some() {
            return &self.revision_files;
        }
        self.pull_files()
    }

    pub fn pull_files(&self) -> &[ChangedFile] {
        self.loaded
            .as_ref()
            .map(|loaded| loaded.files.as_slice())
            .unwrap_or(&[])
    }

    pub fn head_sha(&self) -> Option<&str> {
        self.loaded
            .as_ref()
            .map(|loaded| loaded.pull.head_sha.as_str())
    }

    pub fn revision_shows_head(&self) -> bool {
        match (&self.revision, self.head_sha()) {
            (None, _) => true,
            (Some(revision), Some(head)) => revision.range(head).is_some_and(|(_, to)| to == head),
            (Some(_), None) => false,
        }
    }

    pub fn file_paths(&self) -> Vec<SharedString> {
        self.files()
            .iter()
            .map(|file| SharedString::from(file.path.clone()))
            .collect()
    }

    pub fn status_line(&self) -> Vec<String> {
        let mut parts = Vec::new();
        if let Some(loaded) = &self.loaded {
            let total = loaded.files.len();
            let viewed = loaded
                .files
                .iter()
                .filter(|file| self.viewed.get(&file.path) == Some(&file.blob_sha))
                .count();
            let files = self.files();
            if let Some(path) = &self.selected_file
                && let Some(ix) = files.iter().position(|f| f.path == path.as_ref())
            {
                parts.push(format!("File {} of {}", ix + 1, files.len()));
            }
            parts.push(format!("{viewed}/{total} viewed"));
            if !self.drafts.is_empty() {
                parts.push(format!(
                    "{} pending comment{}",
                    self.drafts.len(),
                    if self.drafts.len() == 1 { "" } else { "s" }
                ));
            }
        }
        if let Some(status) = self.lsp.status_text() {
            parts.push(status);
        }
        parts
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        self.error = None;
        let client = self.client.clone();
        let store = self.store.clone();
        let reference = self.reference.clone();
        let visit = self.loaded.as_ref().map(|loaded| loaded.visit.clone());
        cx.emit(ReviewEvent::Status(format!("Loading {reference}…")));
        self._load_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { session::load(&client, &store, &reference, visit) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(loaded) => this.install(loaded, cx),
                    Err(error) => {
                        this.error = Some(format!("{error:#}"));
                        cx.emit(ReviewEvent::Status(format!(
                            "Failed to load {}",
                            this.reference
                        )));
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn install(&mut self, loaded: Loaded, cx: &mut Context<Self>) {
        let previous_head = self
            .loaded
            .as_ref()
            .map(|previous| previous.pull.head_sha.clone());
        let head_changed = previous_head
            .as_ref()
            .is_some_and(|sha| sha != &loaded.pull.head_sha);
        let first_load = self.loaded.is_none();
        self.threads = Arc::new(loaded.pull.threads.clone());
        self.drafts = Arc::new(loaded.drafts.clone());
        self.viewed = loaded
            .viewed
            .iter()
            .map(|v| (v.path.clone(), v.blob_sha.clone()))
            .collect();
        cx.emit(ReviewEvent::Title(format!(
            "{} #{}",
            loaded.pull.title, loaded.pull.reference.number
        )));
        let whats_new = loaded.whats_new();
        let status = if whats_new.is_empty() {
            match whats_new.since {
                Some(since) => format!(
                    "Nothing new since your last visit {} ago",
                    super::format::relative(since)
                ),
                None => "First visit".to_string(),
            }
        } else {
            format!("Since your last visit: {}", whats_new.summary())
        };
        cx.emit(ReviewEvent::Status(status));
        let loaded = Arc::new(loaded);
        self.loaded = Some(loaded.clone());
        if first_load || head_changed {
            self.full_context = false;
            self.sources = Arc::default();
            self.since = None;
            self.revision = None;
            self.revision_files = Arc::default();
            self.revision_diff = None;
            self.revision_loading = false;
            let patch = crate::diffgen::patch_from_github(&loaded.files);
            self.install_patch(&patch, cx);
            self.fetch_sources(cx);
            self.lsp.head_changed(&loaded, cx);
        }
        if let Some(loaded) = &self.loaded
            && self.selected_file.is_none()
        {
            self.selected_file = loaded.files.first().map(|f| f.path.clone().into());
        }
        if first_load && !whats_new.is_empty() {
            self.jump_to_whats_new(cx);
        }
        cx.emit(ReviewEvent::Changed);
    }

    pub(super) fn install_patch(&mut self, patch: &str, cx: &mut Context<Self>) {
        let anchor = self.diff.read(cx).top_visible_line(DiffSide::Modified);
        self.replace_diff(patch, anchor, cx);
    }

    pub(super) fn replace_diff(
        &mut self,
        patch: &str,
        anchor: Option<DiffLinePosition>,
        cx: &mut Context<Self>,
    ) {
        match DiffFile::parse(patch) {
            Ok(files) => {
                let collapsed: Vec<String> = self
                    .files()
                    .iter()
                    .filter(|file| self.viewed.get(&file.path) == Some(&file.blob_sha))
                    .map(|file| file.path.clone())
                    .collect();
                let shown = self.with_language_overrides(&files);
                self.base_files = files;
                let files = shown;
                self.diff.update(cx, |state, cx| {
                    state.set_files(files, cx);
                    for path in &collapsed {
                        state.set_file_collapsed(path, true, cx);
                    }
                    if let Some(anchor) = anchor
                        && state.has_line(&anchor)
                    {
                        state.scroll_to_line(anchor, cx);
                    }
                });
            }
            Err(error) => {
                self.error = Some(format!(
                    "Couldn't parse the diff at line {}: {}",
                    error.line(),
                    error.message()
                ));
            }
        }
    }

    fn fetch_sources(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        let generation = self.generation;
        let client = self.client.clone();
        self._sources_task = cx.spawn(async move |this, cx| {
            let fetched = {
                let loaded = loaded.clone();
                cx.background_spawn(async move {
                    let mut sources = Vec::new();
                    session::fetch_sources(
                        &client,
                        &loaded.pull.reference.repo_slug(),
                        &loaded.merge_base,
                        &loaded.pull.head_sha,
                        &loaded.files,
                        |s| sources.push(s),
                    )?;
                    let patch = session::full_patch(&loaded.files, &sources);
                    anyhow::Ok((sources, patch))
                })
                .await
            };
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match fetched {
                    Ok((sources, patch)) => {
                        this.sources = Arc::new(sources);
                        this.full_context = true;
                        if this.revision.is_none() {
                            this.install_patch(&patch, cx);
                        }
                        this.fetch_since_last_visit(cx);
                    }
                    Err(error) => {
                        log::warn!("fetching full sources failed: {error:#}");
                        cx.emit(ReviewEvent::Status(format!(
                            "Showing GitHub's diff; full context unavailable ({error})"
                        )));
                    }
                }
                cx.notify();
            });
        });
    }

    fn fetch_since_last_visit(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        let Some(previous_head) = loaded.visit.previous_head_sha.clone() else {
            return;
        };
        if previous_head == loaded.pull.head_sha {
            return;
        }
        let generation = self.generation;
        let client = self.client.clone();
        self.since_loading = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let slug = loaded.pull.reference.repo_slug();
                    let revision = Revision::SinceLastVisit {
                        from: previous_head.clone(),
                    };
                    let listing = session::revision_files(
                        &client,
                        &slug,
                        &loaded,
                        &revision,
                        &previous_head,
                        &loaded.pull.head_sha,
                    )?;
                    session::revision_diff(
                        &client,
                        &slug,
                        &previous_head,
                        &loaded.pull.head_sha,
                        &listing.files,
                        listing.upstream,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.since_loading = false;
                match result {
                    Ok(diff) => {
                        if diff.files.is_empty() {
                            cx.emit(ReviewEvent::Status(
                                "Head moved since your last visit, but the changed files are identical".into(),
                            ));
                        } else {
                            cx.emit(ReviewEvent::Status(format!(
                                "{} file{} changed since your last visit — press shift-d to see only those changes",
                                diff.files.len(),
                                if diff.files.len() == 1 { "" } else { "s" }
                            )));
                        }
                        let diff = Arc::new(diff);
                        if let Some(loaded) = &this.loaded
                            && let Some(previous) = loaded.visit.previous_head_sha.clone()
                        {
                            this.revision_cache
                                .insert((previous, loaded.pull.head_sha.clone()), diff.clone());
                        }
                        this.since = Some(diff);
                    }
                    Err(error) => log::warn!("computing changes since last visit failed: {error:#}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle_since_last_visit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.revision, Some(Revision::SinceLastVisit { .. })) {
            self.exit_revision(window, cx);
            return;
        }
        let Some(previous_head) = self
            .loaded
            .as_ref()
            .and_then(|loaded| loaded.visit.previous_head_sha.clone())
        else {
            cx.emit(ReviewEvent::Notify(
                "This is your first visit; nothing to compare with".into(),
            ));
            return;
        };
        if Some(previous_head.as_str()) == self.head_sha() {
            cx.emit(ReviewEvent::Notify(
                "Nothing changed since your last visit".into(),
            ));
            return;
        }
        if self.since_loading {
            cx.emit(ReviewEvent::Notify(
                "Still comparing with your last visit…".into(),
            ));
            return;
        }
        if self
            .since
            .as_ref()
            .is_some_and(|since| since.files.is_empty())
        {
            cx.emit(ReviewEvent::Notify(
                "The changed files are identical to your last visit".into(),
            ));
            return;
        }
        self.show_revision(
            Revision::SinceLastVisit {
                from: previous_head,
            },
            window,
            cx,
        );
    }

    fn diff_changed(&mut self, cx: &mut Context<Self>) {
        self.lsp.dismiss_hover(cx);
        if let Some(top) = self.diff.read(cx).top_visible_line(DiffSide::Modified)
            && self.selected_file.as_ref() != Some(top.path())
        {
            self.selected_file = Some(top.path().clone());
            if let Some(ix) = self.file_row_index(top.path()) {
                self.files_scroll
                    .scroll_to_item(ix, ScrollStrategy::Nearest);
            }
        }
        cx.notify();
    }

    pub fn focus_diff(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.diff.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.editor.is_some() {
            self.cancel_comment(window, cx);
            return true;
        }
        if self.lsp.dismiss_hover(cx) {
            return true;
        }
        if self.peek.is_some() {
            self.close_peek(window, cx);
            return true;
        }
        if self.diff.read(cx).selected_lines().is_some() {
            self.diff
                .update(cx, |state, cx| state.set_selected_lines(None, cx));
            return true;
        }
        if self.search.is_some() {
            self.close_search(window, cx);
            return true;
        }
        if self.revision.is_some() {
            self.exit_revision(window, cx);
            return true;
        }
        false
    }

    pub fn scroll_to_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_file = Some(path.to_string().into());
        self.diff.update(cx, |state, cx| {
            state.set_file_collapsed(path, false, cx);
            state.scroll_to_file(path, cx);
        });
        self.focus_diff(window, cx);
        cx.notify();
    }

    pub fn move_file(&mut self, direction: isize, cx: &mut Context<Self>) {
        let files = self.files();
        if files.is_empty() {
            return;
        }
        let current = self
            .selected_file
            .as_ref()
            .and_then(|path| files.iter().position(|f| f.path.as_str() == path.as_ref()));
        let ix = match current {
            Some(ix) => ix.saturating_add_signed(direction).min(files.len() - 1),
            None => 0,
        };
        let path = files[ix].path.clone();
        self.selected_file = Some(path.clone().into());
        if let Some(row) = self.file_row_index(&path) {
            self.files_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.diff.update(cx, |state, cx| {
            state.set_file_collapsed(&path, false, cx);
            state.scroll_to_file(&path, cx);
        });
        cx.notify();
    }

    pub fn next_change(&mut self, cx: &mut Context<Self>) {
        self.diff.update(cx, |state, cx| state.next_change(cx));
    }

    pub fn previous_change(&mut self, cx: &mut Context<Self>) {
        self.diff.update(cx, |state, cx| state.previous_change(cx));
    }

    pub(super) fn thread_positions(&self) -> Vec<(usize, DiffLinePosition)> {
        let mut positions: Vec<(usize, DiffLinePosition)> = self
            .threads
            .iter()
            .enumerate()
            .filter_map(|(ix, thread)| {
                let line = thread.line?;
                Some((
                    ix,
                    DiffLinePosition::new(
                        thread.path.clone(),
                        diff_side(thread.side),
                        line as usize,
                    ),
                ))
            })
            .collect();
        let order: HashMap<&str, usize> = self
            .files()
            .iter()
            .enumerate()
            .map(|(ix, file)| (file.path.as_str(), ix))
            .collect();
        positions.sort_by_key(|(_, position)| {
            (
                order
                    .get(position.path().as_ref())
                    .copied()
                    .unwrap_or(usize::MAX),
                position.line(),
            )
        });
        positions
    }

    pub fn move_thread(&mut self, direction: isize, cx: &mut Context<Self>) {
        let positions = self.thread_positions();
        if positions.is_empty() {
            cx.emit(ReviewEvent::Status(
                "No comment threads on visible lines".into(),
            ));
            return;
        }
        let current = self
            .thread_cursor
            .and_then(|thread_ix| positions.iter().position(|(ix, _)| *ix == thread_ix));
        let next = match current {
            Some(ix) => (ix as isize + direction).rem_euclid(positions.len() as isize) as usize,
            None if direction < 0 => positions.len() - 1,
            None => 0,
        };
        let (thread_ix, position) = positions[next].clone();
        self.thread_cursor = Some(thread_ix);
        self.reveal_thread(thread_ix, position, cx);
    }

    pub(super) fn reveal_thread(
        &mut self,
        thread_ix: usize,
        position: DiffLinePosition,
        cx: &mut Context<Self>,
    ) {
        self.thread_cursor = Some(thread_ix);
        self.selected_file = Some(position.path().clone());
        self.diff.update(cx, |state, cx| {
            state.set_file_collapsed(position.path(), false, cx);
            state.scroll_to_line(position, cx);
        });
        cx.notify();
    }

    pub fn toggle_viewed(&mut self, cx: &mut Context<Self>) {
        if self.revision.is_some() {
            cx.emit(ReviewEvent::Notify(
                "Files are marked viewed from the full diff; press escape to return to it".into(),
            ));
            return;
        }
        let Some(path) = self.selected_file.clone() else {
            return;
        };
        let Some(file) = self
            .files()
            .iter()
            .find(|f| f.path.as_str() == path.as_ref())
            .cloned()
        else {
            return;
        };
        let viewed = self.viewed.get(&file.path) == Some(&file.blob_sha);
        self.set_viewed(&file, !viewed, cx);
        if !viewed {
            self.move_file(1, cx);
        }
    }

    pub(super) fn set_viewed(&mut self, file: &ChangedFile, viewed: bool, cx: &mut Context<Self>) {
        if viewed {
            self.markdown_previews.remove(file.path.as_str());
            self.viewed.insert(file.path.clone(), file.blob_sha.clone());
        } else {
            self.viewed.remove(&file.path);
        }
        if let Err(error) =
            self.store
                .set_file_viewed(&self.reference, &file.path, &file.blob_sha, viewed)
        {
            log::warn!("saving viewed state failed: {error:#}");
        }
        self.diff.update(cx, |state, cx| {
            state.set_file_collapsed(&file.path, viewed, cx)
        });
        cx.notify();
    }

    pub fn set_split(&mut self, split: bool, cx: &mut Context<Self>) {
        let mode = if split {
            DiffMode::Split
        } else {
            DiffMode::Unified
        };
        let layout = if split {
            crate::config::DiffLayout::Split
        } else {
            crate::config::DiffLayout::Unified
        };
        if let Err(error) = self.store.set_diff_layout(layout) {
            log::warn!("saving diff layout failed: {error:#}");
        }
        self.diff.update(cx, |state, cx| state.set_mode(mode, cx));
        if let Some(peek) = &self.peek {
            peek.diff.update(cx, |state, cx| state.set_mode(mode, cx));
        }
    }

    pub fn toggle_wrap(&mut self, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        cx.notify();
    }

    pub fn toggle_line_numbers(&mut self, cx: &mut Context<Self>) {
        self.line_numbers = !self.line_numbers;
        cx.notify();
    }

    pub fn set_zen(&mut self, zen: bool, cx: &mut Context<Self>) {
        self.header_visible = !zen;
        cx.notify();
    }

    pub fn toggle_header(&mut self, cx: &mut Context<Self>) {
        self.header_visible = !self.header_visible;
        cx.notify();
    }

    pub fn set_inline_unit(&mut self, unit: Option<DiffInlineUnit>, cx: &mut Context<Self>) {
        self.diff
            .update(cx, |state, cx| state.set_inline_unit(unit, cx));
    }

    pub fn set_context_lines(&mut self, lines: Option<usize>, cx: &mut Context<Self>) {
        self.diff
            .update(cx, |state, cx| state.set_context_lines(lines, cx));
    }

    pub fn expand_context(&mut self, expand: bool, cx: &mut Context<Self>) {
        self.diff.update(cx, |state, cx| {
            if expand {
                state.expand_unchanged(cx);
            } else {
                state.collapse_unchanged(cx);
            }
        });
    }

    pub fn jump_to_whats_new(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        let Some(since) = loaded.visit.previous_opened_at else {
            return;
        };
        let mut first: Option<(jiff::Timestamp, usize)> = None;
        for (ix, thread) in self.threads.iter().enumerate() {
            for comment in &thread.comments {
                if comment.created_at > since
                    && comment.author != loaded.pull.viewer
                    && first.is_none_or(|(at, _)| comment.created_at < at)
                {
                    first = Some((comment.created_at, ix));
                }
            }
        }
        if let Some((_, ix)) = first {
            self.jump_to_thread(ix, cx);
        }
        self.conversation_jump = Some(0);
        cx.emit(ReviewEvent::ShowConversation);
        cx.notify();
    }

    pub fn discard_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending = self.drafts.len();
        let summary = self
            .store
            .draft_review(&self.reference)
            .map(|review| !review.body.trim().is_empty())
            .unwrap_or(false);
        if pending == 0 && !summary && self.editor.is_none() {
            cx.emit(ReviewEvent::Notify("No pending review to discard".into()));
            return;
        }
        let description = match (pending, summary) {
            (0, _) => "The review summary you wrote will be deleted.".to_string(),
            (n, false) => format!(
                "{n} pending comment{} will be deleted. Nothing has been sent to GitHub.",
                if n == 1 { "" } else { "s" }
            ),
            (n, true) => format!(
                "{n} pending comment{} and the review summary will be deleted. Nothing has been sent to GitHub.",
                if n == 1 { "" } else { "s" }
            ),
        };
        let review = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let review = review.clone();
            alert
                .icon(Icon::new(IconName::TriangleAlert).text_color(cx.theme().warning))
                .confirm()
                .title("Discard pending review?")
                .description(description.clone())
                .button_props(
                    gpui_kit::component::dialog::DialogButtonProps::default()
                        .ok_text("Discard")
                        .ok_variant(gpui_kit::component::button::ButtonVariant::Danger),
                )
                .on_ok(move |_, window, cx| {
                    let _ = review.update(cx, |this, cx| this.clear_pending(window, cx));
                    true
                })
        });
    }

    fn clear_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.store.clear_drafts(&self.reference) {
            cx.emit(ReviewEvent::Notify(format!("Couldn't discard: {error}")));
            return;
        }
        self.drafts = Arc::default();
        self.editor = None;
        self.focus_diff(window, cx);
        cx.emit(ReviewEvent::Notify("Discarded the pending review".into()));
        cx.emit(ReviewEvent::Changed);
        cx.notify();
    }

    pub fn mark_all_seen(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        match self
            .store
            .mark_all_seen(&self.reference, &loaded.pull.head_sha)
        {
            Ok(()) => cx.emit(ReviewEvent::Notify("Marked everything as seen".into())),
            Err(error) => cx.emit(ReviewEvent::Notify(format!("Couldn't save: {error}"))),
        }
        self.loaded = None;
        self.refresh(cx);
    }

    pub fn open_in_browser(&mut self, cx: &mut Context<Self>) {
        cx.open_url(&self.url());
    }

    pub fn comment_on_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let range = self.diff.read(cx).selected_lines().or_else(|| {
            self.hovered_line.as_ref().map(|line| {
                DiffLineRange::new(line.path().clone(), line.side(), line.line(), line.line())
            })
        });
        match range {
            Some(range) => self.start_comment(range, window, cx),
            None => cx.emit(ReviewEvent::Notify(
                "Select lines first: click or drag line numbers".into(),
            )),
        }
    }

    pub fn start_comment(
        &mut self,
        range: DiffLineRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.revision.is_some() {
            cx.emit(ReviewEvent::Notify(
                "Comments are anchored to the full diff; press escape to return to it first".into(),
            ));
            return;
        }
        let (start, end) = if range.start() <= range.end() {
            (range.start(), range.end())
        } else {
            (range.end(), range.start())
        };
        let side = model_side(range.end_side());
        let target = EditorTarget::New {
            path: range.path().to_string(),
            side,
            start_line: (start < end).then_some(start as u64),
            line: end as u64,
        };
        self.open_editor(target, String::new(), window, cx);
    }

    pub(super) fn open_editor(
        &mut self,
        target: EditorTarget,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = CommentEditor::new(target, initial, window, cx);
        self.editor = Some(editor);
        cx.notify();
    }

    pub fn cancel_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.focus_diff(window, cx);
        cx.notify();
    }

    pub fn close_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.peek = None;
        self.peek_history.clear();
        self.peek_highlight = None;
        self.focus_diff(window, cx);
        cx.notify();
    }

    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.peek_history.pop() {
            Some(previous) => {
                self.peek = Some(previous);
                self.peek_highlight = None;
                cx.notify();
            }
            None => self.close_peek(window, cx),
        }
    }

    pub(super) fn show_peek(&mut self, peek: Peek, cx: &mut Context<Self>) {
        if let Some(previous) = self.peek.take() {
            self.peek_history.push(previous);
            if self.peek_history.len() > 20 {
                self.peek_history.remove(0);
            }
        }
        self.peek = Some(peek);
        cx.notify();
    }

    fn render_diff(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.loading && self.loaded.is_none() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_4()
                .child(super::loading::large("review-loading", cx))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("Loading {}…", self.reference)),
                )
                .into_any_element();
        }
        if self.revision_loading && self.revision_files.is_empty() {
            let title = self
                .revision
                .as_ref()
                .map(|revision| revision.title())
                .unwrap_or_default();
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_4()
                .child(super::loading::large("revision-loading", cx))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("Comparing {title}…")),
                )
                .into_any_element();
        }
        if let Some(error) = &self.error
            && self.loaded.is_none()
        {
            return v_flex()
                .size_full()
                .p_6()
                .gap_3()
                .child(div().font_medium().child("Couldn't load the pull request"))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(error.clone()),
                )
                .child(
                    Button::new("retry")
                        .label("Retry")
                        .w_auto()
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
                .into_any_element();
        }
        if self.diff.read(cx).files().is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(gpui_kit::assets::IconName::FileDiff).size_8())
                .child("No changes")
                .into_any_element();
        }
        let model = AnnotationModel::build(self, cx);
        let previews = self.markdown_preview_texts(cx);
        let mut annotations: Vec<_> = previews
            .keys()
            .map(|path| {
                DiffAnnotation::file(
                    SharedString::from(format!("{}{path}", super::syntax::PREVIEW_PREFIX)),
                    path.clone(),
                )
            })
            .collect();
        annotations.extend(model.annotations());
        let full_context = self.full_context;
        let this = cx.entity().downgrade();
        let hover_model = this.clone();
        let click_model = this.clone();
        let add_model = this.clone();
        let line_hover_model = this.clone();
        let viewed = Arc::new(self.viewed.clone());
        let files: Arc<HashMap<String, ChangedFile>> = Arc::new(if self.revision.is_some() {
            HashMap::new()
        } else {
            self.files()
                .iter()
                .map(|file| (file.path.clone(), file.clone()))
                .collect()
        });
        let header_entity = this.clone();
        let detected = self.detected_languages();
        let overrides = Arc::new(self.language_overrides.clone());
        let previewing = Arc::new(previews.keys().cloned().collect::<HashSet<_>>());
        let mut decorations = self.lsp.decorations();
        decorations.extend(self.rebased_decorations(cx));
        let mut span_highlights = self.lsp.span_highlights();
        span_highlights.extend(self.search_highlights(cx));
        let text_cursor = self.lsp.text_cursor();
        Diff::new(&self.diff)
            .line_number(self.line_numbers)
            .soft_wrap(self.wrap)
            .hover_highlight(DiffHoverHighlight::LineNumber)
            .hunk_separator(DiffHunkSeparator::Simple)
            .change_indicator(DiffChangeIndicator::Bars)
            .annotations(annotations)
            .render_annotation(move |annotation, window, cx| {
                match previews.get(annotation.path()).filter(|_| {
                    annotation
                        .id()
                        .to_string()
                        .starts_with(super::syntax::PREVIEW_PREFIX)
                }) {
                    Some((text, partial)) => super::syntax::render_markdown_preview(
                        annotation.path(),
                        text,
                        *partial,
                        full_context,
                        cx,
                    ),
                    None => model.render(annotation, window, cx),
                }
            })
            .decorations(decorations)
            .span_highlights(span_highlights)
            .when_some(text_cursor, |this, cursor| this.text_cursor(cursor))
            .render_header_suffix(move |file, _, cx| {
                let path = file.path().to_string();
                let changed = files.get(&path).cloned();
                let is_viewed = changed
                    .as_ref()
                    .is_some_and(|f| viewed.get(&f.path) == Some(&f.blob_sha));
                let entity = header_entity.clone();
                let controls = super::syntax::render_file_controls(
                    file,
                    detected.get(file.path()).cloned(),
                    overrides.contains_key(&path),
                    previewing.contains(file.path()),
                    entity.clone(),
                    cx,
                );
                h_flex()
                    .gap_1()
                    .child(controls)
                    .when(changed.is_some(), |this| {
                        this.child(
                            Button::new(SharedString::from(format!("viewed-{path}")))
                                .ghost()
                                .xsmall()
                                .icon(if is_viewed {
                                    Icon::new(gpui_kit::assets::IconName::SquareCheck)
                                } else {
                                    Icon::new(IconName::Square)
                                })
                                .label("Viewed")
                                .toggled(is_viewed)
                                .text_color(if is_viewed {
                                    cx.theme().success
                                } else {
                                    cx.theme().muted_foreground
                                })
                                .on_click(move |_, _, cx| {
                                    if let Some(file) = changed.clone() {
                                        let _ = entity.update(cx, |this, cx| {
                                            this.set_viewed(&file, !is_viewed, cx)
                                        });
                                    }
                                }),
                        )
                    })
            })
            .on_add_annotation(move |range, window, cx| {
                let range = range.clone();
                let _ = add_model.update(cx, |this, cx| this.start_comment(range, window, cx));
            })
            .on_line_hover(move |position, _, cx| {
                let position = position.cloned();
                let _ = line_hover_model.update(cx, |this, _| {
                    this.hovered_line = position;
                });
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
            .size_full()
            .into_any_element()
    }

    fn render_peek(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let peek = self.peek.as_ref()?;
        let title = peek.title.clone();
        let history = self.peek_history.len();
        let multi_file = peek.diff.read(cx).files().len() > 1;
        let peek_decorations: Vec<gpui_kit::component::diff::DiffDecoration> = self
            .peek_highlight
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
                            .span_highlights(self.lsp.span_highlights())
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

impl Render for Review {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rem = window.rem_size();
        let header = self
            .header_visible
            .then(|| self.render_header(window, cx))
            .flatten();
        let peek = self.render_peek(cx);
        let banner = self.render_revision_banner(cx);
        let search = self.render_search_bar(cx);
        let diff = self.render_diff(cx);
        let hover = self.lsp.render_hover(cx);
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .relative()
            .when_some(header, |this, header| this.child(header))
            .when_some(banner, |this, banner| this.child(banner))
            .when_some(search, |this, search| this.child(search))
            .child(div().flex_1().min_h_0().min_w_0().map(|container| {
                let main = match peek {
                    Some(peek) => v_resizable("review-peek")
                        .child(
                            resizable_panel()
                                .size_range(rem * 10. ..rem * 400.)
                                .child(diff),
                        )
                        .child(
                            resizable_panel()
                                .size(rem * 24.)
                                .size_range(rem * 6. ..rem * 80.)
                                .child(peek),
                        )
                        .into_any_element(),
                    None => diff,
                };
                container.child(main)
            }))
            .when_some(hover, |this, hover| this.child(hover))
    }
}
