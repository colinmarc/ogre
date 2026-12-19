use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gpui_kit::component::diff::{DiffFile, DiffMode, DiffState};
use gpui_kit::{App, AppContext as _, Context};

use super::lsp_view::Workspace;
use super::peek::Peek;
use super::review::{Review, ReviewEvent};
use crate::cache;
use crate::github::Client;
use crate::languages::{Launch, Registry, project_root};
use crate::lsp::{LanguageServer, ServerStatus};
use crate::session::Loaded;

/// A running server is one per kind of server and project: its name and the
/// project's directory in the checkout.
type ServerKey = (String, PathBuf);

/// Which server answers for a file.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Route {
    /// Being worked out, which can mean fetching the sources.
    Pending,
    /// The file's language has no server installed, or the file isn't in
    /// the checkout.
    None,
    Server(ServerKey),
}

/// The servers for one commit of the pull request.
struct Side {
    sha: String,
    routes: HashMap<PathBuf, Route>,
    servers: BTreeMap<ServerKey, Result<Arc<LanguageServer>, String>>,
    /// How many rounds of starting servers are under way.
    starting: usize,
}

impl Side {
    fn new(sha: String) -> Self {
        Self {
            sha,
            routes: HashMap::new(),
            servers: BTreeMap::new(),
            starting: 0,
        }
    }
}

/// What asking for a file's server comes to.
pub enum Lookup {
    Ready(Arc<LanguageServer>),
    Starting,
    Failed(String),
    /// Nothing serves this file.
    None,
}

impl Lookup {
    /// Why there is no server to ask, for the user.
    pub fn explanation(&self) -> String {
        match self {
            Lookup::Ready(_) => String::new(),
            Lookup::Starting => "Language server is still starting".into(),
            Lookup::Failed(error) => format!("Language server failed: {error}"),
            Lookup::None => "No language server for this file".into(),
        }
    }
}

#[derive(Default)]
pub struct Servers {
    slug: String,
    /// Bumped when the servers are replaced, so rounds of starting begun
    /// for the old ones are dropped.
    generation: usize,
    head: Option<Side>,
    base: Option<Side>,
}

/// At most this many servers start with the pull request. A change across
/// many projects starts the rest as their files are pointed at.
const AUTO_START_LIMIT: usize = 4;

fn registry(cx: &App) -> Arc<Registry> {
    static REGISTRY: OnceLock<Arc<Registry>> = OnceLock::new();
    REGISTRY
        .get_or_init(|| {
            let config = cx.global::<super::Settings>().config.lsp.clone();
            let zed = if config.zed {
                crate::zed::lsp_settings()
            } else {
                Default::default()
            };
            Arc::new(Registry::new(config, zed))
        })
        .clone()
}

fn describe(name: &str, status: &ServerStatus) -> Option<String> {
    match status {
        ServerStatus::Ready => None,
        ServerStatus::Starting => Some(format!("{name}: starting…")),
        ServerStatus::Indexing(message) => {
            Some(format!("{name}: {}", crate::format::truncate(message, 40)))
        }
        ServerStatus::Failed(error) => Some(format!(
            "{name} failed: {}",
            crate::format::truncate(error, 60)
        )),
    }
}

/// One line on how the servers named are doing: the first that isn't ready,
/// or all of them ready.
fn summarize(servers: &[(&str, ServerStatus)], preparing: bool) -> Option<String> {
    if let Some(busy) = servers
        .iter()
        .find_map(|(name, status)| describe(name, status))
    {
        return Some(busy);
    }
    if preparing {
        return Some("LSP: starting…".into());
    }
    let mut names: Vec<&str> = servers.iter().map(|(name, _)| *name).collect();
    names.dedup();
    (!names.is_empty()).then(|| format!("{} ready", names.join(", ")))
}

impl Servers {
    fn side(&self, workspace: Workspace) -> Option<&Side> {
        match workspace {
            Workspace::Head => self.head.as_ref(),
            Workspace::Base => self.base.as_ref(),
        }
    }

    fn side_mut(&mut self, workspace: Workspace) -> Option<&mut Side> {
        match workspace {
            Workspace::Head => self.head.as_mut(),
            Workspace::Base => self.base.as_mut(),
        }
    }

    fn reset(&mut self, loaded: &Loaded) {
        self.generation += 1;
        self.slug = loaded.pull.reference.repo_slug();
        self.head = Some(Side::new(loaded.pull.head_sha.clone()));
        self.base = Some(Side::new(loaded.merge_base.clone()));
    }

    fn running(&self) -> impl Iterator<Item = &Arc<LanguageServer>> {
        [&self.head, &self.base]
            .into_iter()
            .flatten()
            .flat_map(|side| side.servers.values())
            .filter_map(|server| server.as_ref().ok())
    }

    pub fn status_text(&self) -> Option<String> {
        let side = self.head.as_ref()?;
        let statuses: Vec<(&str, ServerStatus)> = side
            .servers
            .iter()
            .map(|((name, _), server)| {
                let status = match server {
                    Ok(server) => server.status(),
                    Err(error) => ServerStatus::Failed(error.clone()),
                };
                (name.as_str(), status)
            })
            .collect();
        summarize(&statuses, side.starting > 0)
    }

    /// The server for a file, or `None` when that hasn't been looked into.
    fn lookup(&self, workspace: Workspace, path: &Path) -> Option<Lookup> {
        let side = self.side(workspace)?;
        Some(match side.routes.get(path)? {
            Route::Pending => Lookup::Starting,
            Route::None => Lookup::None,
            Route::Server(key) => match side.servers.get(key) {
                Some(Ok(server)) => match server.status() {
                    ServerStatus::Failed(error) => Lookup::Failed(error),
                    _ => Lookup::Ready(server.clone()),
                },
                Some(Err(error)) => Lookup::Failed(error.clone()),
                None => Lookup::Starting,
            },
        })
    }
}

/// What a round of starting servers produced.
struct Started {
    routes: Vec<(PathBuf, Route)>,
    servers: Vec<(ServerKey, Result<Arc<LanguageServer>, String>)>,
}

/// Finds and starts the servers for `paths` at one commit, fetching its
/// sources first if any file has a server at all. Runs off the main thread.
/// Servers in `existing` are left alone, and no more than `limit` are
/// started: files whose server is left out get no route, and so another go.
fn start(
    registry: &Registry,
    client: &Client,
    slug: &str,
    sha: &str,
    paths: Vec<PathBuf>,
    existing: &HashSet<ServerKey>,
    limit: usize,
) -> anyhow::Result<Started> {
    let mut started = Started {
        routes: Vec::new(),
        servers: Vec::new(),
    };
    let mut wanted: Vec<(PathBuf, Launch)> = Vec::new();
    for path in paths {
        match registry.launch_for(&path) {
            Some(launch) => wanted.push((path, launch)),
            None => started.routes.push((path, Route::None)),
        }
    }
    if wanted.is_empty() {
        return Ok(started);
    }
    let checkout = cache::ensure_checkout(client, slug, sha)?;
    let target_dir = cache::repo_dir("target", slug);
    for (path, launch) in wanted {
        let Some(root) = project_root(&checkout, &path, launch.markers, launch.outermost) else {
            started.routes.push((path, Route::None));
            continue;
        };
        let key = (launch.name.clone(), root);
        let known = existing.contains(&key) || started.servers.iter().any(|(k, _)| *k == key);
        if !known {
            if started.servers.len() >= limit {
                continue;
            }
            let server =
                LanguageServer::start(&launch, &checkout, &checkout.join(&key.1), &target_dir)
                    .map_err(|error| format!("{error:#}"));
            started.servers.push((key.clone(), server));
        }
        started.routes.push((path, Route::Server(key)));
    }
    Ok(started)
}

impl Review {
    pub(super) fn servers_changed(&mut self, loaded: &Arc<Loaded>, cx: &mut Context<Self>) {
        self.lsp.servers.reset(loaded);
        if !cx.global::<super::Settings>().config.lsp.auto_start {
            return;
        }
        let paths = loaded
            .files
            .iter()
            .map(|f| PathBuf::from(&f.path))
            .collect();
        let entity = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = entity.update(cx, |this, cx| {
                this.start_servers(Workspace::Head, paths, AUTO_START_LIMIT, cx);
            });
        });
    }

    /// Stops every server and starts those for the changed files afresh.
    pub fn start_language_server(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        self.lsp.servers.reset(&loaded);
        self.servers_became_ready(cx);
        let paths = loaded
            .files
            .iter()
            .map(|f| PathBuf::from(&f.path))
            .collect();
        self.start_servers(Workspace::Head, paths, AUTO_START_LIMIT, cx);
        cx.emit(ReviewEvent::Status("Starting language servers…".into()));
    }

    /// The server for a file, starting it first if it hasn't been yet.
    pub(super) fn server_for(
        &mut self,
        workspace: Workspace,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Lookup {
        if let Some(lookup) = self.lsp.servers.lookup(workspace, path) {
            return lookup;
        }
        self.start_servers(workspace, vec![path.to_path_buf()], usize::MAX, cx);
        Lookup::Starting
    }

    fn start_servers(
        &mut self,
        workspace: Workspace,
        paths: Vec<PathBuf>,
        limit: usize,
        cx: &mut Context<Self>,
    ) {
        let registry = registry(cx);
        let client = self.client.clone();
        let slug = self.lsp.servers.slug.clone();
        let generation = self.lsp.servers.generation;
        let Some(side) = self.lsp.servers.side_mut(workspace) else {
            return;
        };
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| !side.routes.contains_key(path))
            .collect();
        if paths.is_empty() {
            return;
        }
        for path in &paths {
            side.routes.insert(path.clone(), Route::Pending);
        }
        side.starting += 1;
        let sha = side.sha.clone();
        let existing: HashSet<ServerKey> = side.servers.keys().cloned().collect();
        let asked = paths.clone();
        cx.notify();
        self.in_background(
            cx,
            move || start(&registry, &client, &slug, &sha, paths, &existing, limit),
            move |this, result, cx| {
                // A reload since then has its own servers to start.
                if this.lsp.servers.generation != generation {
                    return;
                }
                let Some(side) = this.lsp.servers.side_mut(workspace) else {
                    return;
                };
                side.starting = side.starting.saturating_sub(1);
                for path in &asked {
                    if side.routes.get(path) == Some(&Route::Pending) {
                        side.routes.remove(path);
                    }
                }
                match result {
                    Ok(started) => {
                        for (key, server) in started.servers {
                            if let Err(error) = &server {
                                cx.emit(ReviewEvent::Notify(format!("{} failed: {error}", key.0)));
                            }
                            // A server another round started first stays.
                            side.servers.entry(key).or_insert(server);
                        }
                        side.routes.extend(started.routes);
                        this.poll_lsp_status(cx);
                    }
                    Err(error) => {
                        // Not asked for again until the servers are restarted.
                        for path in asked {
                            side.routes.insert(path, Route::None);
                        }
                        cx.emit(ReviewEvent::Notify(format!(
                            "Couldn't start language servers: {error:#}"
                        )));
                    }
                }
            },
        )
        .detach();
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
                        let statuses: Vec<ServerStatus> = this
                            .lsp
                            .servers
                            .running()
                            .map(|server| server.status())
                            .collect();
                        let ready = statuses
                            .iter()
                            .filter(|status| **status == ServerStatus::Ready)
                            .count();
                        if ready != this.lsp.ready_servers {
                            this.lsp.ready_servers = ready;
                            this.servers_became_ready(cx);
                        }
                        statuses.iter().all(|status| {
                            matches!(status, ServerStatus::Ready | ServerStatus::Failed(_))
                        })
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        });
    }

    /// What the servers have written to stderr, in a peek.
    pub fn show_language_server_log(&mut self, cx: &mut Context<Self>) {
        let mut text = String::new();
        for server in self.lsp.servers.running() {
            let log = server.log();
            if !log.is_empty() {
                text.push_str(&format!("# {}\n{log}\n", server.name()));
            }
        }
        if text.is_empty() {
            cx.emit(ReviewEvent::Notify(
                "The language servers have logged nothing".into(),
            ));
            return;
        }
        let file = DiffFile::unchanged("language-servers.log", &text);
        let diff = cx.new(|cx| DiffState::new([file], cx).with_mode(DiffMode::Unified));
        self.show_peek(
            Peek {
                title: "Language server log".into(),
                diff,
                workspace: Workspace::Head,
                highlight: None,
            },
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_names_the_first_server_still_busy() {
        let ready = ServerStatus::Ready;
        assert_eq!(summarize(&[], false), None);
        assert_eq!(summarize(&[], true).as_deref(), Some("LSP: starting…"));
        assert_eq!(
            summarize(
                &[("gopls", ready.clone()), ("rust-analyzer", ready.clone())],
                false
            )
            .as_deref(),
            Some("gopls, rust-analyzer ready")
        );
        // Two projects served by the same kind of server are named once.
        assert_eq!(
            summarize(&[("gopls", ready.clone()), ("gopls", ready.clone())], true).as_deref(),
            Some("LSP: starting…")
        );
        assert_eq!(
            summarize(&[("gopls", ready.clone()), ("gopls", ready.clone())], false).as_deref(),
            Some("gopls ready")
        );
        assert_eq!(
            summarize(
                &[
                    ("gopls", ready),
                    (
                        "rust-analyzer",
                        ServerStatus::Indexing("Indexing: 3/9".into())
                    ),
                    ("vtsls", ServerStatus::Failed("exited".into())),
                ],
                false
            )
            .as_deref(),
            Some("rust-analyzer: Indexing: 3/9")
        );
    }
}
