//! Which language server speaks for a file, and how to start it.
//!
//! Servers are never downloaded. One is used when it can be found: named in
//! the config, set up in Zed's settings, on `PATH`, or installed by Zed.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::LspConfig;

pub struct Language {
    /// The name Zed's settings know the language by.
    pub name: &'static str,
    /// File extensions, each with the language id servers are told.
    pub extensions: &'static [(&'static str, &'static str)],
    /// Files that mark the root of a project.
    pub markers: &'static [&'static str],
    /// Whether the project is rooted at the marker furthest from the file,
    /// as a Cargo workspace is, rather than the nearest.
    pub outermost: bool,
    /// The servers to try, in order.
    pub servers: &'static [&'static str],
}

const LANGUAGES: &[Language] = &[
    Language {
        name: "Rust",
        extensions: &[("rs", "rust")],
        markers: &["Cargo.toml"],
        outermost: true,
        servers: &["rust-analyzer"],
    },
    Language {
        name: "Go",
        extensions: &[("go", "go")],
        markers: &["go.work", "go.mod"],
        outermost: false,
        servers: &["gopls"],
    },
    Language {
        name: "TypeScript",
        extensions: &[
            ("ts", "typescript"),
            ("mts", "typescript"),
            ("cts", "typescript"),
        ],
        markers: &["tsconfig.json", "package.json"],
        outermost: false,
        servers: &["vtsls", "typescript-language-server"],
    },
    Language {
        name: "TSX",
        extensions: &[("tsx", "typescriptreact")],
        markers: &["tsconfig.json", "package.json"],
        outermost: false,
        servers: &["vtsls", "typescript-language-server"],
    },
    Language {
        name: "JavaScript",
        extensions: &[
            ("js", "javascript"),
            ("mjs", "javascript"),
            ("cjs", "javascript"),
            ("jsx", "javascriptreact"),
        ],
        markers: &["jsconfig.json", "tsconfig.json", "package.json"],
        outermost: false,
        servers: &["vtsls", "typescript-language-server"],
    },
    Language {
        name: "Python",
        extensions: &[("py", "python"), ("pyi", "python")],
        markers: &[
            "pyproject.toml",
            "setup.py",
            "setup.cfg",
            "requirements.txt",
            "pyrightconfig.json",
        ],
        outermost: false,
        servers: &["basedpyright", "pyright", "ty", "pylsp"],
    },
    Language {
        name: "C",
        extensions: &[("c", "c"), ("h", "c")],
        markers: &["compile_commands.json", ".clangd", "CMakeLists.txt"],
        outermost: true,
        servers: &["clangd"],
    },
    Language {
        name: "C++",
        extensions: &[
            ("cc", "cpp"),
            ("cpp", "cpp"),
            ("cxx", "cpp"),
            ("hh", "cpp"),
            ("hpp", "cpp"),
            ("hxx", "cpp"),
        ],
        markers: &["compile_commands.json", ".clangd", "CMakeLists.txt"],
        outermost: true,
        servers: &["clangd"],
    },
    Language {
        name: "Zig",
        extensions: &[("zig", "zig")],
        markers: &["build.zig"],
        outermost: false,
        servers: &["zls"],
    },
    Language {
        name: "Ruby",
        extensions: &[("rb", "ruby")],
        markers: &["Gemfile"],
        outermost: false,
        servers: &["ruby-lsp", "solargraph"],
    },
    Language {
        name: "Swift",
        extensions: &[("swift", "swift")],
        markers: &["Package.swift"],
        outermost: false,
        servers: &["sourcekit-lsp"],
    },
    Language {
        name: "Lua",
        extensions: &[("lua", "lua")],
        markers: &[".luarc.json", ".luarc.jsonc"],
        outermost: false,
        servers: &["lua-language-server"],
    },
    Language {
        name: "Shell Script",
        extensions: &[("sh", "shellscript"), ("bash", "shellscript")],
        markers: &[],
        outermost: false,
        servers: &["bash-language-server"],
    },
];

fn extension(path: &Path) -> Option<&str> {
    path.extension().and_then(|extension| extension.to_str())
}

pub fn language_for(path: &Path) -> Option<&'static Language> {
    let extension = extension(path)?;
    LANGUAGES
        .iter()
        .find(|language| language.extensions.iter().any(|(e, _)| *e == extension))
}

/// The language id a server is told a file is in.
pub fn language_id(path: &Path) -> &'static str {
    let Some(extension) = extension(path) else {
        return "plaintext";
    };
    LANGUAGES
        .iter()
        .flat_map(|language| language.extensions)
        .find(|(e, _)| *e == extension)
        .map(|(_, id)| *id)
        .unwrap_or(match extension {
            "toml" => "toml",
            "md" => "markdown",
            _ => "plaintext",
        })
}

/// Where Zed keeps a server it installed.
enum ZedInstall {
    None,
    /// A file in the server's directory named `<prefix>…`, newest last.
    Binary(&'static str),
    /// The same for a directory, with the binary at a path inside it.
    Nested(&'static str, &'static str),
    /// A script under the server's directory, run with `node` and arguments.
    Node(&'static str, &'static [&'static str]),
}

struct KnownServer {
    name: &'static str,
    /// Commands to look for on `PATH`: a binary and its arguments.
    commands: &'static [&'static [&'static str]],
    zed: ZedInstall,
    options: fn() -> Value,
}

fn no_options() -> Value {
    Value::Null
}

fn rust_analyzer_options() -> Value {
    json!({
        "checkOnSave": false,
        "cachePriming": { "enable": true },
        // A review reads code behind any feature, so none is left inactive.
        "cargo": { "buildScripts": { "enable": true }, "features": "all" },
        "procMacro": { "enable": true },
        "files": { "watcher": "server" },
    })
}

pub const RUST_ANALYZER: &str = "rust-analyzer";

const SERVERS: &[KnownServer] = &[
    KnownServer {
        name: RUST_ANALYZER,
        commands: &[&["rust-analyzer"]],
        zed: ZedInstall::Binary("rust-analyzer-"),
        options: rust_analyzer_options,
    },
    KnownServer {
        name: "gopls",
        commands: &[&["gopls"]],
        zed: ZedInstall::Binary("gopls_"),
        options: no_options,
    },
    KnownServer {
        name: "vtsls",
        commands: &[&["vtsls", "--stdio"]],
        zed: ZedInstall::Node("node_modules/.bin/vtsls", &["--stdio"]),
        options: no_options,
    },
    KnownServer {
        name: "typescript-language-server",
        commands: &[&["typescript-language-server", "--stdio"]],
        zed: ZedInstall::Node("node_modules/.bin/typescript-language-server", &["--stdio"]),
        options: no_options,
    },
    KnownServer {
        name: "basedpyright",
        commands: &[&["basedpyright-langserver", "--stdio"]],
        zed: ZedInstall::None,
        options: no_options,
    },
    KnownServer {
        name: "pyright",
        commands: &[&["pyright-langserver", "--stdio"]],
        zed: ZedInstall::Node("node_modules/pyright/langserver.index.js", &["--stdio"]),
        options: no_options,
    },
    KnownServer {
        name: "ty",
        commands: &[&["ty", "server"]],
        zed: ZedInstall::None,
        options: no_options,
    },
    KnownServer {
        name: "pylsp",
        commands: &[&["pylsp"]],
        zed: ZedInstall::None,
        options: no_options,
    },
    KnownServer {
        name: "clangd",
        commands: &[&["clangd"]],
        zed: ZedInstall::Nested("clangd_", "bin/clangd"),
        options: no_options,
    },
    KnownServer {
        name: "zls",
        commands: &[&["zls"]],
        zed: ZedInstall::None,
        options: no_options,
    },
    KnownServer {
        name: "ruby-lsp",
        commands: &[&["ruby-lsp"]],
        zed: ZedInstall::None,
        options: no_options,
    },
    KnownServer {
        name: "solargraph",
        commands: &[&["solargraph", "stdio"]],
        zed: ZedInstall::None,
        options: no_options,
    },
    KnownServer {
        name: "sourcekit-lsp",
        commands: &[&["sourcekit-lsp"]],
        zed: ZedInstall::None,
        options: no_options,
    },
    KnownServer {
        name: "lua-language-server",
        commands: &[&["lua-language-server"]],
        zed: ZedInstall::None,
        options: no_options,
    },
    KnownServer {
        name: "bash-language-server",
        commands: &[&["bash-language-server", "start"]],
        zed: ZedInstall::Node("node_modules/.bin/bash-language-server", &["start"]),
        options: no_options,
    },
];

/// Everything needed to start a server for one language.
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub options: Value,
    /// What the server gets when it asks for its configuration.
    pub settings: Value,
    pub markers: &'static [&'static str],
    pub outermost: bool,
}

/// One server's entry under `lsp` in Zed's settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ZedServer {
    pub path: Option<PathBuf>,
    pub arguments: Option<Vec<String>>,
    pub env: Vec<(String, String)>,
    pub options: Value,
    pub settings: Value,
}

/// The parts of Zed's settings that choose and configure language servers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ZedLsp {
    pub servers: HashMap<String, ZedServer>,
    /// `language_servers` by language name.
    pub languages: HashMap<String, Vec<String>>,
}

impl ZedLsp {
    pub fn parse(settings: &Value) -> Self {
        let mut parsed = Self::default();
        let strings = |value: &Value| {
            value.as_array().map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
        };
        if let Some(servers) = settings["lsp"].as_object() {
            for (name, server) in servers {
                let binary = &server["binary"];
                parsed.servers.insert(
                    name.clone(),
                    ZedServer {
                        path: binary["path"].as_str().map(PathBuf::from),
                        arguments: strings(&binary["arguments"]),
                        env: binary["env"]
                            .as_object()
                            .map(|env| {
                                env.iter()
                                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        options: server["initialization_options"].clone(),
                        settings: server["settings"].clone(),
                    },
                );
            }
        }
        if let Some(languages) = settings["languages"].as_object() {
            for (name, language) in languages {
                if let Some(servers) = strings(&language["language_servers"]) {
                    parsed.languages.insert(name.clone(), servers);
                }
            }
        }
        parsed
    }
}

/// Lays `over` on `base`: objects merge key by key, anything else replaces.
pub fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (_, Value::Null) => {}
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                merge(base.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
        (base, over) => *base = over.clone(),
    }
}

/// The value at a dotted path such as `gopls.analyses`, as a server asks for
/// in `workspace/configuration`.
pub fn section<'a>(settings: &'a Value, path: &str) -> &'a Value {
    path.split('.')
        .filter(|part| !part.is_empty())
        .fold(settings, |value, part| &value[part])
}

/// Where to look for things: the directories of `PATH`, Zed's servers.
pub struct Environment {
    pub path: Vec<PathBuf>,
    /// The directory Zed installs language servers under.
    pub zed_languages: Option<PathBuf>,
}

impl Environment {
    /// The process's own `PATH`.
    fn process() -> Self {
        Self {
            path: std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default(),
            zed_languages: zed_languages_dir(),
        }
    }

    pub fn which(&self, binary: &str) -> Option<PathBuf> {
        let named = Path::new(binary);
        if named.components().count() > 1 {
            return named.is_file().then(|| named.to_path_buf());
        }
        self.path
            .iter()
            .map(|dir| dir.join(binary))
            .find(|candidate| candidate.is_file())
    }
}

fn zed_languages_dir() -> Option<PathBuf> {
    [
        dirs::data_dir().map(|data| data.join("Zed")),
        dirs::data_dir().map(|data| data.join("zed")),
        dirs::home_dir().map(|home| home.join(".local").join("share").join("zed")),
    ]
    .into_iter()
    .flatten()
    .map(|dir| dir.join("languages"))
    .find(|dir| dir.is_dir())
}

const PATH_START: &str = "__OGRE_PATH__";
const PATH_END: &str = "__OGRE_END__";

fn parse_shell_path(output: &str) -> Vec<PathBuf> {
    let Some(start) = output.rfind(PATH_START) else {
        return Vec::new();
    };
    let rest = &output[start + PATH_START.len()..];
    let path = rest.split(PATH_END).next().unwrap_or_default();
    std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect()
}

/// The `PATH` of the user's login shell. An app opened from the Finder or
/// the Dock has a bare `PATH`, without the directories their shell adds.
fn shell_path() -> &'static [PathBuf] {
    static SHELL_PATH: OnceLock<Vec<PathBuf>> = OnceLock::new();
    SHELL_PATH.get_or_init(|| {
        let Some(shell) = std::env::var_os("SHELL") else {
            return Vec::new();
        };
        let script = format!("printf '{PATH_START}%s{PATH_END}' \"$PATH\"");
        let Ok(mut child) = Command::new(shell)
            .args(["-l", "-i", "-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return Vec::new();
        };
        // A shell profile can hang; the servers on the bare `PATH` and in
        // Zed's directory are still found without it.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Vec::new();
                }
            }
        }
        let mut output = String::new();
        if let Some(mut stdout) = child.stdout.take() {
            let _ = std::io::Read::read_to_string(&mut stdout, &mut output);
        }
        parse_shell_path(&output)
    })
}

fn newest(dir: &Path, prefix: &str, file: bool) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(prefix) && !name.ends_with(".metadata")
        })
        .map(|entry| entry.path())
        .filter(|path| if file { path.is_file() } else { path.is_dir() })
        .max()
}

fn rustup_rust_analyzer(environment: &Environment) -> Option<PathBuf> {
    let rustup = environment.which("rustup")?;
    let output = Command::new(rustup)
        .args(["which", "rust-analyzer"])
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !path.is_empty()).then(|| PathBuf::from(path))
}

/// Chooses and finds servers. Finding one can mean running the user's shell,
/// so lookups belong off the main thread; each is made once.
pub struct Registry {
    config: LspConfig,
    zed: ZedLsp,
    found: Mutex<HashMap<&'static str, Option<Launch>>>,
}

impl Registry {
    pub fn new(config: LspConfig, zed: ZedLsp) -> Self {
        Self {
            config,
            zed,
            found: Mutex::default(),
        }
    }

    /// The names of the servers to try for a language, in order: the
    /// config's choice, then Zed's, then the usual ones.
    fn candidates(&self, language: &Language) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let chosen = self
            .config
            .languages
            .get(language.name)
            .or_else(|| self.zed.languages.get(language.name));
        for name in chosen.into_iter().flatten() {
            // Zed's list can exclude servers and stand in for "the rest".
            if !name.starts_with('!') && name != "..." {
                names.push(name.clone());
            }
        }
        let excluded = |name: &str| {
            chosen
                .into_iter()
                .flatten()
                .any(|entry| entry.strip_prefix('!') == Some(name))
        };
        for name in language.servers {
            if !excluded(name) && !names.iter().any(|n| n == name) {
                names.push(name.to_string());
            }
        }
        names
    }

    fn locate(&self, name: &str, environment: &Environment) -> Option<(PathBuf, Vec<String>)> {
        let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let known = SERVERS.iter().find(|server| server.name == name);
        if let Some(command) = self
            .config
            .servers
            .get(name)
            .and_then(|s| s.command.as_ref())
            && let Some((program, args)) = command.split_first()
        {
            return Some((environment.which(program)?, args.to_vec()));
        }
        if name == RUST_ANALYZER {
            let configured = std::env::var_os("OGRE_RUST_ANALYZER")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .or_else(|| self.config.rust_analyzer.clone());
            if let Some(path) = configured {
                return Some((path, Vec::new()));
            }
        }
        if let Some(zed) = self.zed.servers.get(name)
            && let Some(path) = &zed.path
            // A path that has gone stale doesn't hide the server elsewhere.
            && let Some(program) = environment.which(&path.to_string_lossy())
        {
            let args = zed.arguments.clone().unwrap_or_else(|| {
                known
                    .and_then(|known| known.commands.first())
                    .map(|command| strings(&command[1..]))
                    .unwrap_or_default()
            });
            return Some((program, args));
        }
        let known = known?;
        if name == RUST_ANALYZER
            && let Some(path) = rustup_rust_analyzer(environment)
        {
            return Some((path, Vec::new()));
        }
        for command in known.commands {
            if let Some(program) = environment.which(command[0]) {
                return Some((program, strings(&command[1..])));
            }
        }
        let installed = environment.zed_languages.as_ref()?.join(name);
        match known.zed {
            ZedInstall::None => None,
            ZedInstall::Binary(prefix) => Some((newest(&installed, prefix, true)?, Vec::new())),
            ZedInstall::Nested(prefix, inner) => {
                let binary = newest(&installed, prefix, false)?.join(inner);
                binary.is_file().then_some((binary, Vec::new()))
            }
            ZedInstall::Node(script, args) => {
                let script = installed.join(script);
                if !script.exists() {
                    return None;
                }
                let mut arguments = vec![script.to_string_lossy().into_owned()];
                arguments.extend(strings(args));
                Some((environment.which("node")?, arguments))
            }
        }
    }

    fn launch(&self, name: &str, language: &Language, environment: &Environment) -> Option<Launch> {
        let (program, args) = self.locate(name, environment)?;
        let mut options = SERVERS
            .iter()
            .find(|server| server.name == name)
            .map_or(Value::Null, |server| (server.options)());
        let zed = self.zed.servers.get(name);
        if let Some(zed) = zed {
            merge(&mut options, &zed.options);
        }
        let configured = self.config.servers.get(name);
        if let Some(configured) = configured
            && let Ok(over) = serde_json::to_value(&configured.initialization_options)
            && over.as_object().is_some_and(|over| !over.is_empty())
        {
            merge(&mut options, &over);
        }
        Some(Launch {
            name: name.to_string(),
            program,
            args,
            env: zed.map(|zed| zed.env.clone()).unwrap_or_default(),
            options,
            settings: zed.map_or(Value::Null, |zed| zed.settings.clone()),
            markers: language.markers,
            outermost: language.outermost,
        })
    }

    fn find_in(&self, language: &Language, environment: &Environment) -> Option<Launch> {
        self.candidates(language)
            .iter()
            .find_map(|name| self.launch(name, language, environment))
    }

    /// How to start the server for `path`'s language, if it has one that can
    /// be found.
    pub fn launch_for(&self, path: &Path) -> Option<Launch> {
        let language = language_for(path)?;
        if let Some(found) = self.found.lock().unwrap().get(language.name) {
            return found.clone();
        }
        let mut environment = Environment::process();
        let mut found = self.find_in(language, &environment);
        if found.is_none() {
            environment.path.extend(shell_path().iter().cloned());
            found = self.find_in(language, &environment);
        }
        self.found
            .lock()
            .unwrap()
            .insert(language.name, found.clone());
        found
    }
}

/// The directory to start a server in for the file at `relative` under
/// `checkout`, relative to the checkout: the directory holding one of
/// `markers`, nearest the file or furthest from it, else the checkout
/// itself. `None` when the file isn't in the checkout.
pub fn project_root(
    checkout: &Path,
    relative: &Path,
    markers: &[&str],
    outermost: bool,
) -> Option<PathBuf> {
    if relative.is_absolute() || !checkout.join(relative).is_file() {
        return None;
    }
    let mut found = None;
    let mut directory = relative.parent();
    while let Some(dir) = directory {
        if markers
            .iter()
            .any(|marker| checkout.join(dir).join(marker).exists())
        {
            found = Some(dir.to_path_buf());
            if !outermost {
                break;
            }
        }
        directory = dir.parent();
    }
    Some(found.unwrap_or_default())
}

/// A server set up by hand in the config.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// The program and its arguments.
    pub command: Option<Vec<String>>,
    pub initialization_options: BTreeMap<String, toml::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ogre-languages-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, path: &str) -> PathBuf {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn environment(scratch: &Scratch) -> Environment {
        Environment {
            path: vec![scratch.0.join("bin")],
            zed_languages: Some(scratch.0.join("zed")),
        }
    }

    fn registry(zed: Value) -> Registry {
        Registry::new(LspConfig::default(), ZedLsp::parse(&zed))
    }

    #[test]
    fn files_have_a_language_by_extension() {
        assert_eq!(language_for(Path::new("src/lib.rs")).unwrap().name, "Rust");
        assert_eq!(language_for(Path::new("a/b.tsx")).unwrap().name, "TSX");
        assert_eq!(language_for(Path::new("x.hpp")).unwrap().name, "C++");
        assert!(language_for(Path::new("README.md")).is_none());
        assert!(language_for(Path::new("Makefile")).is_none());
        assert_eq!(language_id(Path::new("src/lib.rs")), "rust");
        assert_eq!(language_id(Path::new("a.jsx")), "javascriptreact");
        assert_eq!(language_id(Path::new("Cargo.toml")), "toml");
        assert_eq!(language_id(Path::new("README.md")), "markdown");
        assert_eq!(language_id(Path::new("Makefile")), "plaintext");
    }

    #[test]
    fn a_project_is_rooted_at_its_marker() {
        let scratch = Scratch::new("roots");
        scratch.file("Cargo.toml");
        scratch.file("crates/a/Cargo.toml");
        scratch.file("crates/a/src/lib.rs");
        scratch.file("web/package.json");
        scratch.file("web/app/package.json");
        scratch.file("web/app/src/index.ts");
        scratch.file("scripts/run.sh");
        let root = |path: &str, markers: &[&str], outermost| {
            project_root(&scratch.0, Path::new(path), markers, outermost)
        };
        // A Cargo workspace is rooted at its outermost manifest.
        assert_eq!(
            root("crates/a/src/lib.rs", &["Cargo.toml"], true),
            Some(PathBuf::new())
        );
        assert_eq!(
            root("crates/a/src/lib.rs", &["Cargo.toml"], false),
            Some(PathBuf::from("crates/a"))
        );
        assert_eq!(
            root(
                "web/app/src/index.ts",
                &["tsconfig.json", "package.json"],
                false
            ),
            Some(PathBuf::from("web/app"))
        );
        // Without a marker, the checkout is the project.
        assert_eq!(root("scripts/run.sh", &[], false), Some(PathBuf::new()));
        assert_eq!(
            root("scripts/run.sh", &["go.mod"], false),
            Some(PathBuf::new())
        );
        // A file from outside the checkout has no project in it.
        assert_eq!(root("missing/lib.rs", &["Cargo.toml"], true), None);
        assert_eq!(
            project_root(&scratch.0, &scratch.0.join("Cargo.toml"), &[], false),
            None
        );
    }

    #[test]
    fn a_server_on_the_path_is_found_with_its_arguments() {
        let scratch = Scratch::new("path");
        let binary = scratch.file("bin/typescript-language-server");
        let launch = registry(json!({}))
            .find_in(
                language_for(Path::new("a.ts")).unwrap(),
                &environment(&scratch),
            )
            .unwrap();
        assert_eq!(launch.name, "typescript-language-server");
        assert_eq!(launch.program, binary);
        assert_eq!(launch.args, ["--stdio"]);
        assert_eq!(launch.markers, ["tsconfig.json", "package.json"]);
    }

    #[test]
    fn zeds_installed_servers_are_found() {
        let scratch = Scratch::new("zed");
        scratch.file("zed/gopls/gopls_0.24.0_go_1.26.10");
        let newest = scratch.file("zed/gopls/gopls_0.25.0_go_1.26.10");
        scratch.file("zed/gopls/gopls_0.25.0_go_1.26.10.metadata");
        let environment = environment(&scratch);
        let registry = registry(json!({}));
        let launch = registry
            .find_in(language_for(Path::new("main.go")).unwrap(), &environment)
            .unwrap();
        assert_eq!((launch.program, launch.args), (newest, Vec::new()));

        // A server that is a script needs `node` to run it.
        let script = scratch.file("zed/vtsls/node_modules/.bin/vtsls");
        let typescript = language_for(Path::new("a.ts")).unwrap();
        assert!(registry.find_in(typescript, &environment).is_none());
        let node = scratch.file("bin/node");
        let launch = registry.find_in(typescript, &environment).unwrap();
        assert_eq!(launch.name, "vtsls");
        assert_eq!(launch.program, node);
        assert_eq!(launch.args, [script.to_string_lossy().as_ref(), "--stdio"]);
    }

    #[test]
    fn zeds_settings_choose_and_configure_servers() {
        let scratch = Scratch::new("settings");
        let ty = scratch.file("opt/ty");
        scratch.file("bin/pyright-langserver");
        let analyzer = scratch.file("bin/rust-analyzer");
        let registry = registry(json!({
            "lsp": {
                "ty": { "binary": { "path": ty, "arguments": ["server"], "env": { "A": "b" } } },
                "rust-analyzer": {
                    "initialization_options": { "cargo": { "features": ["x"] }, "extra": 1 },
                    "settings": { "a": { "b": 2 } },
                },
            },
            "languages": { "Python": { "language_servers": ["ty", "!pyright", "..."] } },
        }));
        let environment = environment(&scratch);
        let python = language_for(Path::new("a.py")).unwrap();
        assert_eq!(registry.candidates(python), ["ty", "basedpyright", "pylsp"]);
        let launch = registry.find_in(python, &environment).unwrap();
        assert_eq!(launch.name, "ty");
        assert_eq!(launch.program, ty);
        assert_eq!(launch.args, ["server"]);
        assert_eq!(launch.env, [("A".to_string(), "b".to_string())]);

        let launch = registry
            .find_in(language_for(Path::new("a.rs")).unwrap(), &environment)
            .unwrap();
        assert_eq!(launch.program, analyzer);
        // Zed's options lie over the built-in ones.
        assert_eq!(launch.options["cargo"]["features"], json!(["x"]));
        assert_eq!(
            launch.options["cargo"]["buildScripts"]["enable"],
            json!(true)
        );
        assert_eq!(launch.options["extra"], json!(1));
        assert_eq!(section(&launch.settings, "a.b"), &json!(2));
        assert_eq!(section(&launch.settings, "a.missing.deeper"), &Value::Null);
        assert_eq!(section(&launch.settings, ""), &launch.settings);
    }

    #[test]
    fn a_stale_path_in_zeds_settings_is_passed_over() {
        let scratch = Scratch::new("stale");
        let ty = scratch.file("bin/ty");
        let registry = registry(json!({
            "lsp": { "ty": { "binary": { "path": "/nowhere/ty", "arguments": ["server"] } } },
            "languages": { "Python": { "language_servers": ["ty"] } },
        }));
        let launch = registry
            .find_in(
                language_for(Path::new("a.py")).unwrap(),
                &environment(&scratch),
            )
            .unwrap();
        assert_eq!((launch.name.as_str(), launch.program), ("ty", ty));
        assert_eq!(launch.args, ["server"]);
    }

    #[test]
    fn the_config_overrides_zed() {
        let scratch = Scratch::new("config");
        let mine = scratch.file("opt/my-gopls");
        scratch.file("bin/gopls");
        let config: LspConfig = toml::from_str(&format!(
            r#"
            [languages]
            Go = ["my-gopls"]
            [servers.my-gopls]
            command = ["{}", "serve"]
            initialization_options = {{ staticcheck = true }}
            "#,
            mine.display()
        ))
        .unwrap();
        let registry = Registry::new(config, ZedLsp::default());
        let launch = registry
            .find_in(
                language_for(Path::new("main.go")).unwrap(),
                &environment(&scratch),
            )
            .unwrap();
        assert_eq!(launch.name, "my-gopls");
        assert_eq!(launch.program, mine);
        assert_eq!(launch.args, ["serve"]);
        assert_eq!(launch.options, json!({ "staticcheck": true }));
    }

    #[test]
    fn a_language_without_a_server_installed_has_none() {
        let scratch = Scratch::new("none");
        let registry = registry(json!({}));
        assert!(
            registry
                .find_in(
                    language_for(Path::new("a.zig")).unwrap(),
                    &environment(&scratch)
                )
                .is_none()
        );
    }

    #[test]
    fn the_shell_path_is_read_from_between_its_markers() {
        let output = format!("motd\n{PATH_START}/a/bin:/b/bin{PATH_END}trailing");
        assert_eq!(
            parse_shell_path(&output),
            [PathBuf::from("/a/bin"), PathBuf::from("/b/bin")]
        );
        assert!(parse_shell_path("no markers").is_empty());
    }

    #[test]
    fn options_merge_key_by_key() {
        let mut base = json!({ "a": { "b": 1, "c": 2 }, "d": [1] });
        merge(&mut base, &json!({ "a": { "b": 3 }, "d": [2], "e": null }));
        assert_eq!(
            base,
            json!({ "a": { "b": 3, "c": 2 }, "d": [2], "e": null })
        );
        let mut empty = Value::Null;
        merge(&mut empty, &json!({ "x": 1 }));
        assert_eq!(empty, json!({ "x": 1 }));
    }
}
