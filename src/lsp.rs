//! Minimal LSP stdio client, pure Rust (std + serde_json). One-shot sessions:
//! spawn the server, initialize, send requests, collect responses, shutdown.
//! When no server is available for a language the callers fall back to the
//! built-in heuristics, so every code path fails open.

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

pub struct ServerSpec {
    pub lang: &'static str,
    pub name: &'static str,
    pub command: &'static [&'static str],
}

pub const SERVERS: &[ServerSpec] = &[
    ServerSpec { lang: "rust", name: "rust-analyzer", command: &["rust-analyzer"] },
    ServerSpec { lang: "python", name: "pyright", command: &["pyright-langserver", "--stdio"] },
    ServerSpec { lang: "python", name: "pylsp", command: &["pylsp"] },
    ServerSpec { lang: "python", name: "jedi", command: &["jedi-language-server"] },
    ServerSpec { lang: "go", name: "gopls", command: &["gopls"] },
    ServerSpec { lang: "typescript", name: "typescript-language-server", command: &["typescript-language-server", "--stdio"] },
    ServerSpec { lang: "c-family", name: "clangd", command: &["clangd"] },
];

pub fn spec_for(lang: &str) -> Option<&'static ServerSpec> {
    SERVERS
        .iter()
        .find(|s| s.lang == lang && which(&s.command[0]))
}

fn which(binary: &str) -> bool {
    let path = std::env::var("PATH").unwrap_or_default();
    for dir in path.split(':') {
        let p = std::path::Path::new(dir).join(binary);
        if p.is_file() {
            return true;
        }
    }
    false
}

pub fn status() -> Vec<(&'static str, &'static str, bool)> {
    let mut out: Vec<(&'static str, &'static str, bool)> = Vec::new();
    for spec in SERVERS {
        let available = which(&spec.command[0]);
        // Report one row per language: first available server wins.
        if let Some(pos) = out.iter().position(|(l, _, _)| *l == spec.lang) {
            if available && !out[pos].2 {
                out[pos] = (spec.lang, spec.name, true);
            }
        } else {
            out.push((spec.lang, spec.name, available));
        }
    }
    out
}

pub struct Client {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: i64,
    root_uri: String,
    utf8_offsets: bool,
    quiescent: Option<bool>,
}

impl Client {
    pub fn start(spec: &'static ServerSpec, root: &std::path::Path) -> Result<Client> {
        let mut child = Command::new(spec.command[0])
            .args(&spec.command[1..])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("spawn language server {}", spec.name))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
        let mut client = Client {
            child,
            stdin,
            reader: BufReader::new(stdout),
            next_id: 0,
            root_uri: path_to_uri(root),
            utf8_offsets: false,
            quiescent: None,
        };
        let root_uri = client.root_uri.clone();
        let result = client.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {
                    "general": {"positionEncodings": ["utf-8"]},
                    "textDocument": {
                        "synchronization": {"didSave": false, "dynamicRegistration": false}
                    }
                },
                "initializationOptions": {}
            }),
        )?;
        let utf8 = result
            .pointer("/capabilities/general/positionEncodings")
            .and_then(Value::as_array)
            .map(|a| a.iter().any(|v| v.as_str() == Some("utf-8")))
            .unwrap_or(false);
        client.utf8_offsets = utf8;
        client.notify("initialized", json!({}))?;
        Ok(client)
    }

    fn send(&mut self, value: &Value) -> Result<()> {
        let body = serde_json::to_vec(value)?;
        write!(self.stdin, "Content-Length: {}\r\n\r\n", body.len())?;
        self.stdin.write_all(&body)?;
        self.stdin.flush()?;
        Ok(())
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }))?;
        loop {
            let msg = self.read_message()?;
            if msg.get("method").and_then(Value::as_str) == Some("experimental/serverStatus") {
                if let Some(q) = msg.pointer("/params/quiescent").and_then(Value::as_bool) {
                    self.quiescent = Some(q);
                }
                continue;
            }
            let msg_id = msg.get("id").and_then(Value::as_i64);
            if msg_id == Some(id) {
                if let Some(err) = msg.get("error") {
                    return Err(anyhow!("LSP {}: {}", method, err));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            // Notifications and mismatched responses are skipped; a mismatched
            // response would only appear with concurrent requests, which this
            // one-shot client never makes.
        }
    }

    fn read_message(&mut self) -> Result<Value> {
        let mut line = String::new();
        let mut content_length: Option<usize> = None;
        loop {
            line.clear();
            let n = self
                .reader
                .read_line(&mut line)
                .context("read LSP header line")?;
            if n == 0 {
                return Err(anyhow!("language server closed the stream"));
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                content_length = Some(
                    rest.trim()
                        .parse()
                        .context("parse Content-Length header")?,
                );
            }
        }
        let len = content_length.ok_or_else(|| anyhow!("missing Content-Length header"))?;
        let mut body = vec![0u8; len];
        self.reader
            .read_exact(&mut body)
            .context("read LSP message body")?;
        serde_json::from_slice(&body).context("parse LSP message body")
    }

    pub fn did_open(&mut self, path: &std::path::Path, language_id: &str) -> Result<()> {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": path_to_uri(path),
                    "languageId": language_id,
                    "version": 1,
                    "text": text
                }
            }),
        )
    }

    pub fn workspace_symbols(&mut self, query: &str) -> Result<Vec<SymbolHit>> {
        self.workspace_symbols_wait(query, std::time::Duration::from_secs(30))
    }

    /// Servers load project models asynchronously; an empty result right after
    /// startup usually means "still loading", so retry within a deadline.
    pub fn workspace_symbols_wait(
        &mut self,
        query: &str,
        deadline: std::time::Duration,
    ) -> Result<Vec<SymbolHit>> {
        let started = std::time::Instant::now();
        // rust-analyzer signals readiness via experimental/serverStatus; wait
        // for it before the first query when the server reports it at all.
        while self.quiescent != Some(true) {
            if started.elapsed() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            // Pump the stream so pending notifications reach the parser.
            let _ = self.request("workspace/symbol", json!({"query": query, "limit": 1}));
        }
        let mut result;
        loop {
            result = self.request(
                "workspace/symbol",
                json!({"query": query, "limit": 200}),
            )?;
            let empty = result.as_array().map(|a| a.is_empty()).unwrap_or(false);
            if !empty || started.elapsed() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        let items = match result {
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        Ok(items
            .into_iter()
            .filter_map(|item| {
                let name = item.get("name")?.as_str()?.to_string();
                let kind = item.get("kind").and_then(Value::as_i64).unwrap_or(0);
                let loc = item.get("location")?;
                Some(SymbolHit {
                    name,
                    kind: kind_name(kind),
                    path: uri_to_path(loc.get("uri")?.as_str()?),
                    line: (line_of(loc.pointer("/range/start/line")) + 1) as u32,
                    container: item
                        .get("containerName")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
            })
            .collect())
    }

    pub fn references(
        &mut self,
        path: &std::path::Path,
        line0: u32,
        character: u32,
        include_declaration: bool,
    ) -> Result<Vec<Loc>> {
        self.did_open(path, "plaintext")?;
        let result = self.request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": path_to_uri(path)},
                "position": {"line": line0, "character": character},
                "context": {"includeDeclaration": include_declaration}
            }),
        )?;
        Ok(parse_locations(result))
    }

    pub fn definition(
        &mut self,
        path: &std::path::Path,
        line0: u32,
        character: u32,
    ) -> Result<Vec<Loc>> {
        self.did_open(path, "plaintext")?;
        let result = self.request(
            "textDocument/definition",
            json!({
                "textDocument": {"uri": path_to_uri(path)},
                "position": {"line": line0, "character": character}
            }),
        )?;
        // Definition may return Location, Location[] or LocationLink[].
        let locs = match &result {
            Value::Object(o) if o.contains_key("targetUri") => parse_location_links(&result),
            other => parse_locations(other.clone()),
        };
        Ok(locs)
    }

    pub fn shutdown(mut self) {
        let _ = self.request("shutdown", json!({}));
        let _ = self.notify("exit", json!({}));
        let _ = self.child.wait();
    }
}

pub struct SymbolHit {
    pub name: String,
    pub kind: String,
    pub path: String,
    pub line: u32,
    pub container: Option<String>,
}

pub struct Loc {
    pub path: String,
    pub line: u32,
    pub character: u32,
}

fn parse_locations(value: Value) -> Vec<Loc> {
    match value {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|l| parse_location(&l))
            .collect(),
        other => parse_location(&other).into_iter().collect(),
    }
}

fn parse_location(value: &Value) -> Option<Loc> {
    let uri = value.get("uri")?.as_str()?;
    let line = line_of(value.pointer("/range/start/line"));
    let character = value.pointer("/range/start/character").and_then(Value::as_u64).unwrap_or(0);
    Some(Loc {
        path: uri_to_path(uri),
        line: (line + 1) as u32,
        character: character as u32,
    })
}

fn parse_location_links(value: &Value) -> Vec<Loc> {
    match value {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|l| {
                let uri = l.get("targetUri")?.as_str()?.to_string();
                let line = line_of(l.pointer("/targetSelectionRange/start/line"));
                let character = l
                    .pointer("/targetSelectionRange/start/character")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                Some(Loc {
                    path: uri_to_path(&uri),
                    line: (line + 1) as u32,
                    character: character as u32,
                })
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn line_of(value: Option<&Value>) -> u64 {
    value.and_then(Value::as_u64).unwrap_or(0)
}

fn kind_name(kind: i64) -> String {
    let name = match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        21 => "struct",
        22 => "event",
        23 => "operator",
        25 => "type-parameter",
        _ => "symbol",
    };
    name.to_string()
}

fn path_to_uri(path: &std::path::Path) -> String {
    format!("file://{}", path.canonicalize().unwrap_or_else(|_| path.to_path_buf()).display())
}

fn uri_to_path(uri: &str) -> String {
    uri.strip_prefix("file://").unwrap_or(uri).to_string()
}
