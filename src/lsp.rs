use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use lsp_types::{
    ClientCapabilities, GeneralClientCapabilities, GotoDefinitionResponse, Hover, HoverContents,
    InitializeParams, Location, MarkedString, MarkupContent, PositionEncodingKind,
    TextDocumentClientCapabilities, Uri, WindowClientCapabilities, WorkspaceFolder,
};
use serde_json::{Value, json};

use crate::languages::{self, Launch};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerStatus {
    Starting,
    Indexing(String),
    Ready,
    Failed(String),
}

/// One reported piece of work in progress: its token, title and latest
/// detail.
type Progress = (String, String, String);

/// How many lines of a server's stderr are kept.
const LOG_LINES: usize = 500;

pub struct LanguageServer {
    name: String,
    /// The checkout: paths given to and by the server's methods are relative
    /// to it.
    base: PathBuf,
    /// The project inside the checkout the server was started for.
    root: PathBuf,
    options: Value,
    settings: Value,
    /// rust-analyzer says when it is ready itself, and has requests of its
    /// own.
    rust_analyzer: bool,
    progress: Mutex<Vec<Progress>>,
    log: Arc<Mutex<VecDeque<String>>>,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    next_id: AtomicI64,
    pending: Arc<Mutex<HashMap<i64, mpsc::Sender<Result<Value>>>>>,
    status: Arc<Mutex<ServerStatus>>,
    opened: Mutex<HashSet<PathBuf>>,
    utf16_positions: Mutex<bool>,
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Hovers are thrown away once the pointer moves on, so they don't wait long.
const HOVER_TIMEOUT: Duration = Duration::from_secs(10);

const LOADING_RETRIES: usize = 12;
const LOADING_PAUSE: Duration = Duration::from_millis(400);

/// Whether a hover is tsserver's stand-in for one it can't give yet.
fn still_loading(markdown: &str) -> bool {
    markdown.contains("(loading...)")
}

/// What a server says about the symbol at a position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverInfo {
    pub markdown: String,
    /// The bytes of the queried line the hover is about, when the server
    /// says and they are all on that line.
    pub span: Option<Range<usize>>,
}

impl LanguageServer {
    /// Starts the server for the project at `root`, a directory of the
    /// checkout at `base`. Builds a server makes go under `target_dir`.
    pub fn start(
        launch: &Launch,
        base: &Path,
        root: &Path,
        target_dir: &Path,
    ) -> Result<Arc<Self>> {
        std::fs::create_dir_all(target_dir)?;
        let mut child = Command::new(&launch.program)
            .args(&launch.args)
            .current_dir(root)
            .env("CARGO_TARGET_DIR", target_dir)
            .envs(launch.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting {}", launch.program.display()))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;
        let server = Arc::new(Self {
            name: launch.name.clone(),
            base: base.to_path_buf(),
            root: root.to_path_buf(),
            options: launch.options.clone(),
            settings: launch.settings.clone(),
            rust_analyzer: launch.name == languages::RUST_ANALYZER,
            progress: Mutex::default(),
            log: Arc::default(),
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            next_id: AtomicI64::new(1),
            pending: Arc::default(),
            status: Arc::new(Mutex::new(ServerStatus::Starting)),
            opened: Mutex::default(),
            utf16_positions: Mutex::new(false),
        });
        let log = server.log.clone();
        std::thread::Builder::new()
            .name("lsp-stderr".into())
            .spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    let mut log = log.lock().unwrap();
                    if log.len() == LOG_LINES {
                        log.pop_front();
                    }
                    log.push_back(line);
                }
            })?;
        let reader_server = Arc::downgrade(&server);
        std::thread::Builder::new()
            .name("lsp-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let message = match read_message(&mut reader) {
                        Ok(Some(message)) => message,
                        Ok(None) | Err(_) => break,
                    };
                    let Some(server) = reader_server.upgrade() else {
                        break;
                    };
                    server.handle_message(message);
                }
                if let Some(server) = reader_server.upgrade() {
                    let mut status = server.status.lock().unwrap();
                    if !matches!(*status, ServerStatus::Failed(_)) {
                        *status = ServerStatus::Failed("language server exited".into());
                    }
                }
            })?;
        server.initialize()?;
        if !server.rust_analyzer {
            let working = server.working_on();
            let mut status = server.status.lock().unwrap();
            if *status == ServerStatus::Starting {
                *status = working.map_or(ServerStatus::Ready, ServerStatus::Indexing);
            }
        }
        Ok(server)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The last of what the server wrote to stderr.
    pub fn log(&self) -> String {
        let log = self.log.lock().unwrap();
        log.iter().fold(String::new(), |mut text, line| {
            text.push_str(line);
            text.push('\n');
            text
        })
    }

    /// What the server last said it is busy with.
    fn working_on(&self) -> Option<String> {
        let progress = self.progress.lock().unwrap();
        let (_, title, detail) = progress.last()?;
        Some(if detail.is_empty() {
            title.clone()
        } else {
            format!("{title}: {detail}")
        })
    }

    pub fn status(&self) -> ServerStatus {
        self.status.lock().unwrap().clone()
    }

    fn initialize(&self) -> Result<()> {
        let root_uri = path_to_uri(&self.root)?;
        let capabilities = ClientCapabilities {
            text_document: Some(TextDocumentClientCapabilities {
                hover: Some(lsp_types::HoverClientCapabilities {
                    content_format: Some(vec![
                        lsp_types::MarkupKind::Markdown,
                        lsp_types::MarkupKind::PlainText,
                    ]),
                    ..Default::default()
                }),
                definition: Some(lsp_types::GotoCapability {
                    link_support: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            window: Some(WindowClientCapabilities {
                work_done_progress: Some(true),
                ..Default::default()
            }),
            general: Some(GeneralClientCapabilities {
                position_encodings: Some(vec![
                    PositionEncodingKind::UTF8,
                    PositionEncodingKind::UTF16,
                ]),
                ..Default::default()
            }),
            experimental: Some(json!({ "serverStatusNotification": true })),
            ..Default::default()
        };
        #[allow(deprecated)]
        let params = InitializeParams {
            process_id: Some(std::process::id()),
            root_uri: Some(root_uri.clone()),
            capabilities,
            workspace_folders: Some(vec![WorkspaceFolder {
                uri: root_uri,
                name: "workspace".into(),
            }]),
            initialization_options: (!self.options.is_null()).then(|| self.options.clone()),
            ..Default::default()
        };
        let result = self.request("initialize", serde_json::to_value(params)?)?;
        let encoding = result
            .pointer("/capabilities/positionEncoding")
            .and_then(Value::as_str)
            .unwrap_or("utf-16");
        *self.utf16_positions.lock().unwrap() = encoding != "utf-8";
        self.notify("initialized", json!({}))?;
        Ok(())
    }

    fn handle_message(&self, message: Value) {
        if let Some(id) = message.get("id")
            && message.get("method").is_none()
        {
            let id = id.as_i64().unwrap_or_default();
            let sender = self.pending.lock().unwrap().remove(&id);
            if let Some(sender) = sender {
                let result = if let Some(error) = message.get("error") {
                    Err(anyhow!(
                        "{}",
                        error["message"].as_str().unwrap_or("language server error")
                    ))
                } else {
                    Ok(message.get("result").cloned().unwrap_or(Value::Null))
                };
                let _ = sender.send(result);
            }
            return;
        }
        let method = message["method"].as_str().unwrap_or_default().to_string();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if let Some(id) = message.get("id").cloned() {
            let result = match method.as_str() {
                "workspace/configuration" => Value::Array(
                    params["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|item| {
                            let path = item["section"].as_str().unwrap_or_default();
                            languages::section(&self.settings, path).clone()
                        })
                        .collect(),
                ),
                "window/workDoneProgress/create"
                | "client/registerCapability"
                | "client/unregisterCapability" => Value::Null,
                "workspace/workspaceFolders" => Value::Array(Vec::new()),
                _ => Value::Null,
            };
            let _ = self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
            return;
        }
        match method.as_str() {
            "experimental/serverStatus" if self.rust_analyzer => {
                let quiescent = params["quiescent"].as_bool().unwrap_or(false);
                let health = params["health"].as_str().unwrap_or("ok");
                let message = params["message"].as_str().unwrap_or("").to_string();
                let mut status = self.status.lock().unwrap();
                *status = if health == "error" {
                    ServerStatus::Failed(if message.is_empty() {
                        "rust-analyzer reported an error".into()
                    } else {
                        message
                    })
                } else if quiescent {
                    ServerStatus::Ready
                } else {
                    ServerStatus::Indexing(if message.is_empty() {
                        "indexing".into()
                    } else {
                        message
                    })
                };
            }
            "$/progress" => {
                let token = params["token"].to_string();
                let value = &params["value"];
                let text = |key: &str| value[key].as_str().unwrap_or_default().to_string();
                {
                    let mut progress = self.progress.lock().unwrap();
                    match value["kind"].as_str().unwrap_or_default() {
                        "begin" => {
                            progress.retain(|(t, _, _)| *t != token);
                            let title = match text("title") {
                                title if title.is_empty() => "working".to_string(),
                                title => title,
                            };
                            progress.push((token, title, text("message")));
                        }
                        "report" => {
                            if let Some(entry) = progress.iter_mut().find(|(t, _, _)| *t == token) {
                                entry.2 = text("message");
                            }
                        }
                        "end" => progress.retain(|(t, _, _)| *t != token),
                        _ => {}
                    }
                }
                let working = self.working_on();
                let mut status = self.status.lock().unwrap();
                match (&*status, working) {
                    (ServerStatus::Starting | ServerStatus::Failed(_), _) => {}
                    // rust-analyzer says itself when it is done.
                    (ServerStatus::Ready, _) | (_, None) if self.rust_analyzer => {}
                    (_, Some(working)) => *status = ServerStatus::Indexing(working),
                    (_, None) => *status = ServerStatus::Ready,
                }
            }
            _ => {}
        }
    }

    fn send(&self, message: Value) -> Result<()> {
        let body = serde_json::to_vec(&message)?;
        let mut stdin = self.stdin.lock().unwrap();
        write!(stdin, "Content-Length: {}\r\n\r\n", body.len())?;
        stdin.write_all(&body)?;
        stdin.flush()?;
        Ok(())
    }

    fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    pub fn request(&self, method: &str, params: Value) -> Result<Value> {
        self.request_within(method, params, REQUEST_TIMEOUT)
    }

    /// A request abandoned after `timeout`: the server is told to cancel it
    /// and a late reply is dropped.
    fn request_within(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, sender);
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        match receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                let _ = self.notify("$/cancelRequest", json!({ "id": id }));
                bail!("{method} timed out")
            }
        }
    }

    pub fn open(&self, relative: &Path) -> Result<Uri> {
        let absolute = self.base.join(relative);
        let uri = path_to_uri(&absolute)?;
        if self.opened.lock().unwrap().insert(absolute.clone()) {
            let text = std::fs::read_to_string(&absolute)
                .with_context(|| format!("reading {}", absolute.display()))?;
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": languages::language_id(relative),
                        "version": 1,
                        "text": text,
                    }
                }),
            )?;
        }
        Ok(uri)
    }

    fn position(&self, relative: &Path, line: u32, byte_column: usize, line_text: &str) -> Value {
        let _ = relative;
        let character = if *self.utf16_positions.lock().unwrap() {
            line_text[..byte_column.min(line_text.len())]
                .encode_utf16()
                .count()
        } else {
            byte_column
        };
        json!({ "line": line, "character": character })
    }

    pub fn hover(
        &self,
        relative: &Path,
        line: u32,
        byte_column: usize,
        line_text: &str,
    ) -> Result<Option<HoverInfo>> {
        // A TypeScript server answers before it has loaded the project, with
        // a placeholder: worth asking again shortly, not worth showing.
        for _ in 0..LOADING_RETRIES {
            match self.hover_once(relative, line, byte_column, line_text)? {
                Some(info) if still_loading(&info.markdown) => std::thread::sleep(LOADING_PAUSE),
                answer => return Ok(answer),
            }
        }
        Ok(None)
    }

    fn hover_once(
        &self,
        relative: &Path,
        line: u32,
        byte_column: usize,
        line_text: &str,
    ) -> Result<Option<HoverInfo>> {
        let uri = self.open(relative)?;
        let result = self.request_within(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": uri },
                "position": self.position(relative, line, byte_column, line_text),
            }),
            HOVER_TIMEOUT,
        )?;
        if result.is_null() {
            return Ok(None);
        }
        let hover: Hover = serde_json::from_value(result)?;
        let utf16 = *self.utf16_positions.lock().unwrap();
        let span = hover
            .range
            .filter(|range| range.start.line == line && range.end.line == line)
            .map(|range| {
                byte_offset(line_text, range.start.character, utf16)
                    ..byte_offset(line_text, range.end.character, utf16)
            })
            .filter(|span| span.start < span.end && span.contains(&byte_column));
        let markdown = hover_markdown(hover.contents);
        if markdown.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(HoverInfo { markdown, span }))
    }

    pub fn definition(
        &self,
        relative: &Path,
        line: u32,
        byte_column: usize,
        line_text: &str,
    ) -> Result<Vec<Target>> {
        let uri = self.open(relative)?;
        let result = self.request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": uri },
                "position": self.position(relative, line, byte_column, line_text),
            }),
        )?;
        if result.is_null() {
            return Ok(Vec::new());
        }
        let response: GotoDefinitionResponse = serde_json::from_value(result)?;
        let locations = match response {
            GotoDefinitionResponse::Scalar(location) => vec![location],
            GotoDefinitionResponse::Array(locations) => locations,
            GotoDefinitionResponse::Link(links) => links
                .into_iter()
                .map(|link| Location {
                    uri: link.target_uri,
                    range: link.target_selection_range,
                })
                .collect(),
        };
        Ok(locations
            .into_iter()
            .filter_map(|location| self.target(location))
            .collect())
    }

    pub fn references(
        &self,
        relative: &Path,
        line: u32,
        byte_column: usize,
        line_text: &str,
    ) -> Result<Vec<Target>> {
        let locations =
            self.reference_locations(relative, line, byte_column, line_text, REQUEST_TIMEOUT)?;
        Ok(locations
            .into_iter()
            .filter_map(|location| self.target(location))
            .collect())
    }

    /// How many places [`Self::references`] would list, without waiting long
    /// to find out.
    pub fn reference_count(
        &self,
        relative: &Path,
        line: u32,
        byte_column: usize,
        line_text: &str,
    ) -> Result<usize> {
        let locations =
            self.reference_locations(relative, line, byte_column, line_text, HOVER_TIMEOUT)?;
        Ok(locations
            .iter()
            .filter(|location| uri_to_path(&location.uri).is_some())
            .count())
    }

    fn reference_locations(
        &self,
        relative: &Path,
        line: u32,
        byte_column: usize,
        line_text: &str,
        timeout: Duration,
    ) -> Result<Vec<Location>> {
        let uri = self.open(relative)?;
        let result = self.request_within(
            "textDocument/references",
            json!({
                "textDocument": { "uri": uri },
                "position": self.position(relative, line, byte_column, line_text),
                "context": { "includeDeclaration": true },
            }),
            timeout,
        )?;
        if result.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(result)?)
    }

    /// The web page documenting the symbol, from the servers that can say.
    pub fn external_docs(
        &self,
        relative: &Path,
        line: u32,
        byte_column: usize,
        line_text: &str,
    ) -> Result<Option<String>> {
        if !self.rust_analyzer {
            return Ok(None);
        }
        let uri = self.open(relative)?;
        let result = self.request_within(
            "experimental/externalDocs",
            json!({
                "textDocument": { "uri": uri },
                "position": self.position(relative, line, byte_column, line_text),
            }),
            HOVER_TIMEOUT,
        )?;
        Ok(docs_url(&result))
    }

    fn target(&self, location: Location) -> Option<Target> {
        let path = uri_to_path(&location.uri)?;
        let (relative, external) = match path.strip_prefix(&self.base) {
            Ok(relative) => (relative.to_path_buf(), false),
            Err(_) => (path.clone(), true),
        };
        Some(Target {
            absolute: path,
            relative,
            external,
            line: location.range.start.line as usize + 1,
            end_line: location.range.end.line as usize + 1,
        })
    }
}

impl Drop for LanguageServer {
    fn drop(&mut self) {
        let _ = self.send(json!({ "jsonrpc": "2.0", "id": 0, "method": "shutdown" }));
        let _ = self.notify("exit", Value::Null);
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Clone, Debug)]
pub struct Target {
    pub absolute: PathBuf,
    pub relative: PathBuf,
    pub external: bool,
    pub line: usize,
    pub end_line: usize,
}

impl Target {
    pub fn display_path(&self) -> String {
        if !self.external {
            return self.relative.to_string_lossy().into_owned();
        }
        shorten_external(&self.absolute.to_string_lossy()).to_string()
    }
}

/// A path outside the checkout, without the part that says where on this
/// machine dependencies are kept.
fn shorten_external(path: &str) -> &str {
    let after = |marker: &str| path.rfind(marker).map(|ix| &path[ix + marker.len()..]);
    if let Some(rest) = after("/registry/src/") {
        // The registry's own directory comes before the crate's.
        return rest.split_once('/').map_or(rest, |(_, inner)| inner);
    }
    if let Some(rest) = after("/lib/rustlib/src/rust/") {
        return rest;
    }
    [
        "/pkg/mod/",
        "/node_modules/",
        "/site-packages/",
        "/toolchains/",
    ]
    .iter()
    .find_map(|marker| after(marker))
    .unwrap_or(path)
}

/// The page in an `externalDocs` reply: the address itself, or an object
/// with the web and local ones.
fn docs_url(reply: &Value) -> Option<String> {
    let url = reply.as_str().or_else(|| reply["web"].as_str())?;
    (url.starts_with("https://") || url.starts_with("http://")).then(|| url.to_string())
}

/// The byte offset in `line` of a position's `character`, counted in UTF-16
/// units or in bytes, clamped to the line.
fn byte_offset(line: &str, character: u32, utf16: bool) -> usize {
    let character = character as usize;
    if !utf16 {
        let mut offset = character.min(line.len());
        while !line.is_char_boundary(offset) {
            offset -= 1;
        }
        return offset;
    }
    let mut units = 0;
    for (offset, c) in line.char_indices() {
        if units >= character {
            return offset;
        }
        units += c.len_utf16();
    }
    line.len()
}

fn hover_markdown(contents: HoverContents) -> String {
    fn marked(marked: MarkedString) -> String {
        match marked {
            MarkedString::String(text) => text,
            MarkedString::LanguageString(ls) => {
                format!("```{}\n{}\n```", ls.language, ls.value)
            }
        }
    }
    match contents {
        HoverContents::Scalar(m) => marked(m),
        HoverContents::Array(items) => items
            .into_iter()
            .map(marked)
            .collect::<Vec<_>>()
            .join("\n\n---\n\n"),
        HoverContents::Markup(MarkupContent { value, .. }) => value,
    }
}

fn read_message(reader: &mut BufReader<impl std::io::Read>) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length:") {
            content_length = Some(value.trim().parse()?);
        }
    }
    let length = content_length.ok_or_else(|| anyhow!("missing Content-Length"))?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

fn path_to_uri(path: &Path) -> Result<Uri> {
    let mut text = String::from("file://");
    for component in path.to_string_lossy().split('/') {
        if component.is_empty() {
            continue;
        }
        text.push('/');
        for byte in component.bytes() {
            match byte {
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'_'
                | b'.'
                | b'~'
                | b'+'
                | b'@'
                | b'='
                | b','
                | b'('
                | b')' => text.push(byte as char),
                _ => text.push_str(&format!("%{byte:02X}")),
            }
        }
    }
    text.parse()
        .map_err(|e| anyhow!("invalid file URI for {}: {e:?}", path.display()))
}

fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let text = uri.as_str();
    let rest = text.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut ix = 0;
    while ix < raw.len() {
        if raw[ix] == b'%'
            && ix + 2 < raw.len()
            && let Ok(value) =
                u8::from_str_radix(std::str::from_utf8(&raw[ix + 1..ix + 3]).ok()?, 16)
        {
            bytes.push(value);
            ix += 3;
            continue;
        }
        bytes.push(raw[ix]);
        ix += 1;
    }
    Some(PathBuf::from(String::from_utf8(bytes).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_round_trip() -> Result<()> {
        let path = Path::new("/tmp/some dir/src/lib.rs");
        let uri = path_to_uri(path)?;
        assert_eq!(uri.as_str(), "file:///tmp/some%20dir/src/lib.rs");
        assert_eq!(uri_to_path(&uri).unwrap(), path);
        Ok(())
    }

    #[test]
    fn external_paths_are_shortened() {
        let target = Target {
            absolute: PathBuf::from(
                "/Users/me/.cargo/registry/src/index.crates.io-abc/serde-1.0.0/src/lib.rs",
            ),
            relative: PathBuf::new(),
            external: true,
            line: 1,
            end_line: 1,
        };
        assert_eq!(target.display_path(), "serde-1.0.0/src/lib.rs");
    }

    #[test]
    fn toolchain_and_workspace_paths_are_displayed_relative() {
        let mut target = Target {
            absolute: PathBuf::from(
                "/Users/me/.rustup/toolchains/stable-aarch64-apple-darwin/lib/rustlib/src/rust/library/core/src/option.rs",
            ),
            relative: PathBuf::from("src/lib.rs"),
            external: true,
            line: 1,
            end_line: 1,
        };
        assert_eq!(target.display_path(), "library/core/src/option.rs");
        target.absolute = PathBuf::from("/somewhere/else/lib.rs");
        assert_eq!(target.display_path(), "/somewhere/else/lib.rs");
        target.external = false;
        assert_eq!(target.display_path(), "src/lib.rs");
    }

    #[test]
    fn uris_outside_the_file_scheme_have_no_path() {
        let uri: Uri = "https://example.com/a.rs".parse().unwrap();
        assert_eq!(uri_to_path(&uri), None);
    }

    #[test]
    fn positions_convert_to_byte_offsets() {
        let line = "let naïve = 𝒳;";
        assert_eq!(byte_offset(line, 4, true), 4);
        assert_eq!(byte_offset(line, 7, true), 8);
        assert_eq!(byte_offset(line, 14, true), 17);
        assert_eq!(byte_offset(line, 99, true), line.len());
        assert_eq!(byte_offset(line, 8, false), 8);
        assert_eq!(byte_offset(line, 7, false), 6);
        assert_eq!(byte_offset(line, 99, false), line.len());
    }

    #[test]
    fn dependency_paths_are_shortened() {
        for (path, shown) in [
            (
                "/home/me/go/pkg/mod/golang.org/x/text@v0.3.0/a.go",
                "golang.org/x/text@v0.3.0/a.go",
            ),
            (
                "/repo/node_modules/a/node_modules/b/index.d.ts",
                "b/index.d.ts",
            ),
            (
                "/venv/lib/python3.12/site-packages/requests/api.py",
                "requests/api.py",
            ),
            ("/usr/include/stdio.h", "/usr/include/stdio.h"),
        ] {
            assert_eq!(shorten_external(path), shown);
        }
    }

    #[test]
    fn placeholder_hovers_are_recognized() {
        assert!(still_loading(
            "```typescript\n(loading...) import NotFoundHandler\n```"
        ));
        assert!(!still_loading(
            "```typescript\ntype NotFoundHandler = () => Response\n```"
        ));
    }

    #[test]
    fn docs_replies_give_a_web_address() {
        let url = "https://docs.rs/log/latest/log/struct.Record.html";
        assert_eq!(docs_url(&json!(url)).as_deref(), Some(url));
        assert_eq!(
            docs_url(&json!({ "web": url, "local": "file:///target/doc/x.html" })).as_deref(),
            Some(url)
        );
        assert_eq!(
            docs_url(&json!({ "local": "file:///target/doc/x.html" })),
            None
        );
        assert_eq!(docs_url(&json!("file:///etc/passwd")), None);
        assert_eq!(docs_url(&Value::Null), None);
    }

    #[test]
    fn messages_are_framed_by_content_length() -> Result<()> {
        let first = r#"{"id":1}"#;
        let second = r#"{"method":"naïve"}"#;
        let stream = format!(
            "Content-Length: {}\r\nContent-Type: application/json\r\n\r\n{first}Content-Length: {}\r\n\r\n{second}",
            first.len(),
            second.len()
        );
        let mut reader = BufReader::new(stream.as_bytes());
        assert_eq!(
            read_message(&mut reader)?,
            Some(serde_json::json!({ "id": 1 }))
        );
        assert_eq!(
            read_message(&mut reader)?,
            Some(serde_json::json!({ "method": "naïve" }))
        );
        assert_eq!(read_message(&mut reader)?, None);

        let mut headerless = BufReader::new("\r\n{}".as_bytes());
        assert!(read_message(&mut headerless).is_err());
        let mut short = BufReader::new("Content-Length: 10\r\n\r\n{}".as_bytes());
        assert!(read_message(&mut short).is_err());
        Ok(())
    }

    #[test]
    fn hover_contents_become_markdown() {
        let code = MarkedString::LanguageString(lsp_types::LanguageString {
            language: "rust".into(),
            value: "fn f()".into(),
        });
        assert_eq!(
            hover_markdown(HoverContents::Scalar(code.clone())),
            "```rust\nfn f()\n```"
        );
        assert_eq!(
            hover_markdown(HoverContents::Array(vec![
                code,
                MarkedString::String("Docs.".into())
            ])),
            "```rust\nfn f()\n```\n\n---\n\nDocs."
        );
        assert_eq!(
            hover_markdown(HoverContents::Markup(MarkupContent {
                kind: lsp_types::MarkupKind::Markdown,
                value: "**bold**".into(),
            })),
            "**bold**"
        );
    }
}
