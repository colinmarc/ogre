use std::collections::{HashMap, HashSet};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerStatus {
    Starting,
    Indexing(String),
    Ready,
    Failed(String),
}

pub struct LanguageServer {
    root: PathBuf,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    next_id: AtomicI64,
    pending: Arc<Mutex<HashMap<i64, mpsc::Sender<Result<Value>>>>>,
    status: Arc<Mutex<ServerStatus>>,
    opened: Mutex<HashSet<PathBuf>>,
    utf16_positions: Mutex<bool>,
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

pub fn find_rust_analyzer() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("OGRE_RUST_ANALYZER")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }
    let output = Command::new("rustup")
        .args(["which", "rust-analyzer"])
        .output()
        .ok()?;
    if output.status.success() {
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !path.is_empty() {
            return Some(PathBuf::from(path));
        }
    }
    which("rust-analyzer")
}

fn which(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
}

pub fn is_rust_workspace(root: &Path) -> bool {
    root.join("Cargo.toml").exists()
}

impl LanguageServer {
    pub fn start(binary: &Path, root: &Path, target_dir: &Path) -> Result<Arc<Self>> {
        std::fs::create_dir_all(target_dir)?;
        let mut child = Command::new(binary)
            .current_dir(root)
            .env("CARGO_TARGET_DIR", target_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("starting {}", binary.display()))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
        let server = Arc::new(Self {
            root: root.to_path_buf(),
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            next_id: AtomicI64::new(1),
            pending: Arc::default(),
            status: Arc::new(Mutex::new(ServerStatus::Starting)),
            opened: Mutex::default(),
            utf16_positions: Mutex::new(false),
        });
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
        Ok(server)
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
            initialization_options: Some(json!({
                "checkOnSave": false,
                "cachePriming": { "enable": true },
                "cargo": { "buildScripts": { "enable": true } },
                "procMacro": { "enable": true },
                "files": { "watcher": "server" },
            })),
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
                "workspace/configuration" => {
                    let count = params["items"].as_array().map_or(0, Vec::len);
                    Value::Array(vec![Value::Null; count])
                }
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
            "experimental/serverStatus" => {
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
                let value = &params["value"];
                let kind = value["kind"].as_str().unwrap_or("");
                let mut status = self.status.lock().unwrap();
                if *status == ServerStatus::Ready {
                    return;
                }
                if kind == "begin" || kind == "report" {
                    let title = value["title"].as_str().unwrap_or("indexing");
                    let detail = value["message"].as_str().unwrap_or("");
                    let text = if detail.is_empty() {
                        title.to_string()
                    } else {
                        format!("{title}: {detail}")
                    };
                    *status = ServerStatus::Indexing(text);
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
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, sender);
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        match receiver.recv_timeout(REQUEST_TIMEOUT) {
            Ok(result) => result,
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                bail!("{method} timed out")
            }
        }
    }

    pub fn open(&self, relative: &Path) -> Result<Uri> {
        let absolute = self.root.join(relative);
        let uri = path_to_uri(&absolute)?;
        if self.opened.lock().unwrap().insert(absolute.clone()) {
            let text = std::fs::read_to_string(&absolute)
                .with_context(|| format!("reading {}", absolute.display()))?;
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language_id(relative),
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
    ) -> Result<Option<String>> {
        let uri = self.open(relative)?;
        let result = self.request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": uri },
                "position": self.position(relative, line, byte_column, line_text),
            }),
        )?;
        if result.is_null() {
            return Ok(None);
        }
        let hover: Hover = serde_json::from_value(result)?;
        Ok(Some(hover_markdown(hover.contents)))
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
        let uri = self.open(relative)?;
        let result = self.request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": uri },
                "position": self.position(relative, line, byte_column, line_text),
                "context": { "includeDeclaration": true },
            }),
        )?;
        if result.is_null() {
            return Ok(Vec::new());
        }
        let locations: Vec<Location> = serde_json::from_value(result)?;
        Ok(locations
            .into_iter()
            .filter_map(|location| self.target(location))
            .collect())
    }

    fn target(&self, location: Location) -> Option<Target> {
        let path = uri_to_path(&location.uri)?;
        let (relative, external) = match path.strip_prefix(&self.root) {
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
        if self.external {
            let text = self.absolute.to_string_lossy();
            match text.find("/registry/src/") {
                Some(ix) => {
                    let rest = &text[ix + "/registry/src/".len()..];
                    match rest.split_once('/') {
                        Some((_, inner)) => inner.to_string(),
                        None => rest.to_string(),
                    }
                }
                None => match text.find("/toolchains/") {
                    Some(ix) => {
                        let rest = &text[ix + "/toolchains/".len()..];
                        match rest.split_once("/lib/rustlib/src/rust/") {
                            Some((_, inner)) => inner.to_string(),
                            None => rest.to_string(),
                        }
                    }
                    None => text.into_owned(),
                },
            }
        } else {
            self.relative.to_string_lossy().into_owned()
        }
    }
}

fn language_id(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => "rust",
        Some("toml") => "toml",
        Some("md") => "markdown",
        _ => "plaintext",
    }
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
    fn language_ids_follow_the_extension() {
        assert_eq!(language_id(Path::new("src/lib.rs")), "rust");
        assert_eq!(language_id(Path::new("Cargo.toml")), "toml");
        assert_eq!(language_id(Path::new("README.md")), "markdown");
        assert_eq!(language_id(Path::new("Makefile")), "plaintext");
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
