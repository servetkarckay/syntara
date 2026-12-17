//! MCP stdio server: newline-delimited JSON-RPC 2.0 over stdin/stdout.
//! Exposes the same read-only navigation primitives as the CLI so agents
//! (OpenCode and any MCP client) can use Syntara as a tool.

use crate::index;
use crate::util::{self, log_error};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

const PROTOCOL_VERSION: &str = "2024-11-05";

fn tool_defs() -> Vec<Value> {
    vec![
        json!({
            "name": "syntara_find_symbol",
            "description": "Find code symbols (functions, classes, methods, structs, traits) in the current repository by name substring. Returns file, line, kind and parent.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Case-insensitive substring of the symbol name"},
                    "kind": {"type": "string", "description": "Optional filter: function, method, class, struct, enum, trait, interface, module, impl, type, record"},
                    "limit": {"type": "integer", "description": "Maximum results, default 20"}
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "syntara_symbol",
            "description": "Look up one symbol by exact name and return its definition location with parent scope.",
            "inputSchema": {
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"]
            }
        }),
        json!({
            "name": "syntara_references",
            "description": "Find textual references to a symbol name across indexed source files. Definition lines are flagged.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "limit": {"type": "integer", "description": "Maximum results, default 50"}
                },
                "required": ["name"]
            }
        }),
        json!({
            "name": "syntara_overview",
            "description": "Repository map: files and symbol counts per top-level directory and language.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "description": "Max top-level directories to list, default 50"}
                }
            }
        }),
        json!({
            "name": "syntara_search",
            "description": "Literal text search across indexed source files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "limit": {"type": "integer", "description": "Maximum results, default 50"}
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "syntara_stats",
            "description": "Index statistics: files, symbols, kinds and languages.",
            "inputSchema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": "syntara_rename",
            "description": "Rename a symbol repository-wide (identifier word-boundary replacement with diff preview). Preview-only unless apply is true; refuses to target an existing symbol unless force is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "old": {"type": "string", "description": "Existing identifier name"},
                    "new": {"type": "string", "description": "New identifier name"},
                    "apply": {"type": "boolean", "description": "Write the changes; default false (preview)"},
                    "force": {"type": "boolean", "description": "Allow targeting a name that already exists as a symbol; default false"}
                },
                "required": ["old", "new"]
            }
        }),
        json!({
            "name": "syntara_replace_symbol",
            "description": "Replace the body of one symbol while keeping its signature. Preview-only unless apply is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "body": {"type": "string", "description": "New body lines"},
                    "file": {"type": "string", "description": "Narrow to one file prefix when the name is ambiguous"},
                    "apply": {"type": "boolean", "description": "Write the changes; default false (preview)"}
                },
                "required": ["name", "body"]
            }
        }),
        json!({
            "name": "syntara_insert_after",
            "description": "Insert text lines directly after a symbol's block. Preview-only unless apply is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "text": {"type": "string"},
                    "file": {"type": "string"},
                    "apply": {"type": "boolean", "description": "Write the changes; default false (preview)"}
                },
                "required": ["name", "text"]
            }
        }),
        json!({
            "name": "syntara_graph",
            "description": "File-to-file dependency graph recovered from imports and symbol references. Compact JSON result with nodes and weighted edges; falls back to a text summary when larger than SYNTARA_MCP_MAX_BYTES.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "imports_only": {"type": "boolean", "description": "Skip the symbol-reference pass"},
                    "limit": {"type": "integer", "description": "Max edges, default 1000 (max 5000)"}
                }
            }
        }),
        json!({
            "name": "syntara_understand",
            "description": "Deterministic codebase understanding: entry points, hub files, spreaders, orphan files, biggest files. JSON result.",
            "inputSchema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": "syntara_impact",
            "description": "Reverse dependency impact for a file: direct dependents and transitive dependents (who breaks if this file changes). JSON result.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "Repo-relative file path or unique suffix"},
                    "depth": {"type": "integer", "description": "Transitive depth (default 2, max 8)"},
                    "limit": {"type": "integer", "description": "Max dependents listed per list, default 100 (max 500)"}
                },
                "required": ["file"]
            }
        }),
        json!({
            "name": "syntara_hotspots",
            "description": "Most connected files by dependency degree (incoming/outgoing/total). Useful to find risky hub files. JSON result.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "description": "Max rows per list (default 15)"}
                }
            }
        }),
        json!({
            "name": "syntara_visualize",
            "description": "Write a self-contained offline HTML map of the repository graph and return its path. No network access.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "output": {"type": "string", "description": "Output HTML path; default syntara-map.html in the repository root"},
                    "imports_only": {"type": "boolean"}
                }
            }
        }),
        json!({
            "name": "syntara_lsp_status",
            "description": "Report which language servers are available and which languages fall back to heuristics.",
            "inputSchema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": "syntara_definition",
            "description": "LSP textDocument/definition for FILE:LINE[:COLUMN] (1-based). Requires a language server for the file's language; otherwise unavailable.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "location": {"type": "string", "description": "FILE:LINE or FILE:LINE:COL, 1-based"}
                },
                "required": ["location"]
            }
        }),
    ]
}

fn text_result(text: String) -> Value {
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": false
    })
}

fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
}

fn max_bytes() -> usize {
    util::env_num("SYNTARA_MCP_MAX_BYTES", 16_000)
}

/// Keep plain-text MCP output inside a token-friendly budget. JSON results
/// are bounded by their own limits instead so they stay parseable.
fn cap_text(text: String) -> String {
    let limit = max_bytes();
    if text.len() <= limit {
        return text;
    }
    let total = text.len();
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_string();
    out.push_str(&format!(
        "\n... truncated: showing {} of {} bytes; narrow the query, lower limit, or raise SYNTARA_MCP_MAX_BYTES",
        end, total
    ));
    out
}

fn call_tool(name: &str, args: &Value) -> Value {
    let root = index::repo_root();
    let result = std::panic::catch_unwind(|| -> anyhow::Result<String> {
        let idx = index::ensure(&root, util::env_truthy("SYNTARA_FORCE_INDEX"))?;
        match name {
            "syntara_find_symbol" => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                let kind = args.get("kind").and_then(Value::as_str);
                let limit = (args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize).clamp(1, 200);
                let hits = index::find(&idx, query, kind, limit);
                let mut text = format!(
                    "Syntara: {} symbol(s) matching '{}'{}\n",
                    hits.len(),
                    query,
                    kind.map(|k| format!(" (kind {})", k)).unwrap_or_default()
                );
                for (f, s) in &hits {
                    text.push_str(&format!(
                        "{}:{} {} {}{}\n",
                        f.path,
                        s.line,
                        s.kind,
                        s.name,
                        s.parent
                            .as_ref()
                            .map(|p| format!(" (in {})", p))
                            .unwrap_or_default()
                    ));
                }
                Ok(cap_text(text))
            }
            "syntara_symbol" => {
                let name = args.get("name").and_then(Value::as_str).unwrap_or("");
                let hits = index::exact(&idx, name);
                if hits.is_empty() {
                    return Ok(format!("Syntara: no symbol named '{}' found.", name));
                }
                let mut text = format!("Syntara: {} definition(s) of '{}'\n", hits.len(), name);
                for (f, s) in &hits {
                    text.push_str(&format!(
                        "{}:{} {} {}{}  |  {}\n",
                        f.path,
                        s.line,
                        s.kind,
                        s.name,
                        s.parent
                            .as_ref()
                            .map(|p| format!(" (in {})", p))
                            .unwrap_or_default(),
                        s.signature
                    ));
                }
                Ok(cap_text(text))
            }
            "syntara_references" => {
                let name = args.get("name").and_then(Value::as_str).unwrap_or("");
                let limit = (args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize).clamp(1, 200);
                let refs = index::references(&idx, name, limit)?;
                let defs = refs.iter().filter(|r| r.defining).count();
                let mut text = format!(
                    "Syntara: {} reference(s) to '{}' ({} definition line(s))\n",
                    refs.len(),
                    name,
                    defs
                );
                for r in &refs {
                    text.push_str(&format!(
                        "{}:{}{} {}\n",
                        r.path,
                        r.line,
                        if r.defining { " [definition]" } else { "" },
                        r.text
                    ));
                }
                Ok(cap_text(text))
            }
            "syntara_overview" => {
                let stats = index::stats(&idx);
                let mut text = format!(
                    "Syntara overview: {} files, {} symbols in {}\n",
                    stats["files_indexed"], stats["symbols"], stats["root"]
                );
                let limit = (args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize).clamp(1, 500);
                let dirs = index::overview(&idx);
                for (dir, kinds, files) in dirs.iter().take(limit) {
                    let kinds_txt = kinds
                        .iter()
                        .map(|(k, v)| format!("{}={}", k, v))
                        .collect::<Vec<_>>()
                        .join(", ");
                    text.push_str(&format!("{}: {} files [{}]\n", dir, files, kinds_txt));
                }
                if dirs.len() > limit {
                    text.push_str(&format!("... {} more director(ies)\n", dirs.len() - limit));
                }
                Ok(cap_text(text))
            }
            "syntara_search" => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                let limit = (args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize).clamp(1, 200);
                let hits = index::search(&idx, query, limit)?;
                let mut text = format!("Syntara: {} hit(s) for '{}'\n", hits.len(), query);
                for (path, line, text_line) in &hits {
                    text.push_str(&format!("{}:{} {}\n", path, line, text_line));
                }
                Ok(cap_text(text))
            }
            "syntara_rename" => {
                let old = args.get("old").and_then(Value::as_str).unwrap_or("");
                let new = args.get("new").and_then(Value::as_str).unwrap_or("");
                let apply = args.get("apply").and_then(Value::as_bool).unwrap_or(false);
                let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
                let mut result = crate::edit::rename(&idx, old, new, apply, force)?;
                if let Some(obj) = result.as_object_mut() {
                    if let Some(plan) = obj.get_mut("plan").and_then(Value::as_array_mut) {
                        const MAX_PLAN_FILES: usize = 40;
                        if plan.len() > MAX_PLAN_FILES {
                            let omitted = plan.len() - MAX_PLAN_FILES;
                            plan.truncate(MAX_PLAN_FILES);
                            obj.insert("plan_omitted_files".to_string(), json!(omitted));
                        }
                    }
                }
                Ok(compact(&result))
            }
            "syntara_replace_symbol" => {
                let name = args.get("name").and_then(Value::as_str).unwrap_or("");
                let body = args.get("body").and_then(Value::as_str).unwrap_or("");
                let file = args.get("file").and_then(Value::as_str);
                let apply = args.get("apply").and_then(Value::as_bool).unwrap_or(false);
                let result = crate::edit::replace_symbol_body(&idx, name, body, file, apply)?;
                Ok(compact(&result))
            }
            "syntara_insert_after" => {
                let name = args.get("name").and_then(Value::as_str).unwrap_or("");
                let text = args.get("text").and_then(Value::as_str).unwrap_or("");
                let file = args.get("file").and_then(Value::as_str);
                let apply = args.get("apply").and_then(Value::as_bool).unwrap_or(false);
                let result = crate::edit::insert_after_symbol(&idx, name, text, file, apply)?;
                Ok(compact(&result))
            }
            "syntara_graph" => {
                let imports_only = args.get("imports_only").and_then(Value::as_bool).unwrap_or(false);
                let arg_limit = args.get("limit").and_then(Value::as_u64).unwrap_or(1000) as usize;
                let env_limit = crate::util::env_num("SYNTARA_MCP_MAX_EDGES", 1000);
                let max_edges = arg_limit.clamp(1, 5000).min(env_limit.max(1));
                let g = crate::graph::build(&idx, !imports_only, max_edges);
                let body = compact(&g.to_json());
                if body.len() > max_bytes() {
                    return Ok(format!(
                        "{}\n[graph JSON {} bytes exceeds SYNTARA_MCP_MAX_BYTES={}; returning text summary. Pass a smaller limit or run `syntara graph --json`.]",
                        g.text_summary(),
                        body.len(),
                        max_bytes()
                    ));
                }
                Ok(body)
            }
            "syntara_understand" => {
                let g = crate::graph::build(
                    &idx,
                    true,
                    crate::util::env_num("SYNTARA_MAX_EDGES", 5000),
                );
                Ok(compact(&crate::graph::understand(&idx, &g)))
            }
            "syntara_impact" => {
                let file = args.get("file").and_then(Value::as_str).unwrap_or("");
                let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(2) as usize;
                let limit = (args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize).clamp(1, 500);
                let g = crate::graph::build(&idx, true, crate::util::env_num("SYNTARA_MAX_EDGES", 5000));
                let mut result = crate::graph::impact(&g, file, depth.clamp(1, 8));
                let mut truncated = false;
                if let Some(obj) = result.as_object_mut() {
                    for key in ["direct_dependents", "transitive_dependents"] {
                        if let Some(arr) = obj.get_mut(key).and_then(Value::as_array_mut) {
                            if arr.len() > limit {
                                arr.truncate(limit);
                                truncated = true;
                            }
                        }
                    }
                    if let Some(layers) = obj.get_mut("layers").and_then(Value::as_array_mut) {
                        for layer in layers.iter_mut() {
                            if let Some(files) = layer.get_mut("files").and_then(Value::as_array_mut) {
                                if files.len() > limit {
                                    files.truncate(limit);
                                    truncated = true;
                                }
                            }
                        }
                    }
                    obj.insert("limit".to_string(), json!(limit));
                    obj.insert("truncated".to_string(), json!(truncated));
                }
                Ok(compact(&result))
            }
            "syntara_hotspots" => {
                let limit = (args.get("limit").and_then(Value::as_u64).unwrap_or(15) as usize).clamp(1, 200);
                let g = crate::graph::build(&idx, true, crate::util::env_num("SYNTARA_MAX_EDGES", 5000));
                Ok(compact(&crate::graph::hotspots(&g, limit)))
            }
            "syntara_visualize" => {
                let imports_only = args.get("imports_only").and_then(Value::as_bool).unwrap_or(false);
                let g = crate::graph::build(
                    &idx,
                    !imports_only,
                    crate::util::env_num("SYNTARA_MAX_EDGES", 5000),
                );
                let html = crate::visualize::render(&g.to_json());
                let out = args
                    .get("output")
                    .and_then(Value::as_str)
                    .map(|p| root.join(p))
                    .unwrap_or_else(|| root.join("syntara-map.html"));
                crate::util::atomic_write(&out, html.as_bytes())?;
                Ok(format!(
                    "Syntara: wrote {} ({} bytes, offline map, open in a browser)",
                    out.display(),
                    html.len()
                ))
            }
            "syntara_lsp_status" => {
                let mut text = String::from("Syntara language servers:\n");
                for (lang, name, available) in crate::lsp::status() {
                    text.push_str(&format!(
                        "{}: {} ({})\n",
                        lang,
                        name,
                        if available { "available" } else { "not installed; heuristics are used" }
                    ));
                }
                Ok(cap_text(text))
            }
            "syntara_definition" => {
                let location = args.get("location").and_then(Value::as_str).unwrap_or("");
                let mut parts = location.split(':');
                let file = parts.next().unwrap_or("");
                let line: usize = parts.next().and_then(|l| l.parse().ok()).unwrap_or(0);
                let col: usize = parts.next().and_then(|c| c.parse().ok()).unwrap_or(0);
                if file.is_empty() || line == 0 {
                    return Ok("Syntara: location must be FILE:LINE or FILE:LINE:COL.".to_string());
                }
                let lang = crate::symbols::language_for(file).unwrap_or("plaintext").to_string();
                let Some(spec) = crate::lsp::spec_for(&lang) else {
                    return Ok(format!(
                        "Syntara: no language server available for {}; use syntara_symbol/syntara_references instead.",
                        lang
                    ));
                };
                let full = root.join(file);
                let mut client = crate::lsp::Client::start(spec, &root)?;
                let locs = client.definition(&full, (line - 1) as u32, col as u32)?;
                client.shutdown();
                if locs.is_empty() {
                    return Ok(format!("Syntara: no definition found for {}.", location));
                }
                let mut text = format!("Syntara: {} definition(s) for {}\n", locs.len(), location);
                for l in &locs {
                    text.push_str(&format!("{}:{}:{}\n", l.path, l.line, l.character + 1));
                }
                Ok(cap_text(text))
            }
            "syntara_stats" => Ok(compact(&index::stats(&idx))),
            other => Ok(format!("Syntara: unknown tool '{}'.", other)),
        }
    });
    match result {
        Ok(Ok(text)) => text_result(text),
        Ok(Err(e)) => json!({
            "content": [{"type": "text", "text": format!("Syntara error: {:#}", e)}],
            "isError": true
        }),
        Err(_) => {
            log_error("mcp tool panicked");
            json!({
                "content": [{"type": "text", "text": "Syntara error: internal panic; failing closed."}],
                "isError": true
            })
        }
    }
}

fn handle(request: &Value) -> Option<Value> {
    let method = request.get("method").and_then(Value::as_str)?;
    let id = request.get("id").cloned();
    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "syntara", "version": env!("CARGO_PKG_VERSION")}
            }
        }),
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"tools": tool_defs()}
        }),
        "tools/call" => {
            let name = request
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = request.pointer("/params/arguments").cloned().unwrap_or(json!({}));
            json!({"jsonrpc": "2.0", "id": id, "result": call_tool(&name, &args)})
        }
        m if m.starts_with("notifications/") => return None,
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": format!("Method not found: {}", other)}
        }),
    };
    Some(response)
}

pub fn run() -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => handle(&msg),
            Err(_) => Some(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {"code": -32700, "message": "Parse error"}
            })),
        };
        if let Some(resp) = response {
            if let Ok(text) = serde_json::to_string(&resp) {
                let _ = writeln!(out, "{}", text);
                let _ = out.flush();
            }
        }
    }
    0
}
