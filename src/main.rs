#[macro_use]
mod util;

mod edit;
mod graph;
mod index;
mod lsp;
mod mcp;
mod symbols;
mod visualize;

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::path::PathBuf;
use util::{ensure_dir, state_dir};

#[derive(Parser, Debug)]
#[command(
    name = "syntara",
    version,
    about = "Syntara: terminal-based semantic code navigation (symbols, references, overview)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Build or refresh the symbol index for the current repository
    Index {
        /// Rebuild even if the index is fresh
        #[arg(long)]
        force: bool,
        /// Operate on this directory instead of the current one
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// List symbols matching a query
    Symbols {
        /// Case-insensitive substring of the symbol name (empty: all)
        query: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        file: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        json: bool,
        /// Query a configured language server (workspace/symbol) when available
        #[arg(long)]
        lsp: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Show definition locations of one exact symbol
    Symbol {
        name: String,
        #[arg(long)]
        json: bool,
        /// Query the configured language server when available
        #[arg(long)]
        lsp: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Find references to a symbol name across the repository
    Refs {
        name: String,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        json: bool,
        /// Use the language server when available
        #[arg(long)]
        lsp: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Repository map: files and symbols per directory
    Overview {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Index statistics
    Stats {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Literal text search across indexed files
    Search {
        query: String,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Language server availability and status
    Lsp,
    /// Rename a symbol (and its word-boundary occurrences) repository-wide
    Rename {
        old: String,
        new: String,
        /// Write the changes; without this flag the plan is preview-only
        #[arg(long)]
        apply: bool,
        /// Allow renaming to a name that already exists as a symbol
        #[arg(long)]
        force: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Replace the body of one symbol, keeping its signature
    Replace {
        name: String,
        /// New body text; use --body-file to read from a file
        #[arg(long)]
        body: Option<String>,
        #[arg(long)]
        body_file: Option<PathBuf>,
        /// Narrow to one file when the name is ambiguous
        #[arg(long)]
        file: Option<String>,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Insert text after a symbol's block
    InsertAfter {
        name: String,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        text_file: Option<PathBuf>,
        #[arg(long)]
        file: Option<String>,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// File-to-file dependency graph (imports plus symbol references)
    Graph {
        /// Skip the symbol-reference pass and use imports only
        #[arg(long)]
        imports_only: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Deterministic codebase understanding: entry points, hubs, orphans
    Understand {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Render the graph as a self-contained offline HTML map
    Visualize {
        /// Output path (default: syntara-map.html in the repository root)
        #[arg(long)]
        output: Option<PathBuf>,
        /// Skip the symbol-reference pass
        #[arg(long)]
        imports_only: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Reverse dependency impact: what depends on a file (direct + transitive)
    Impact {
        /// File path (repo-relative or suffix)
        file: String,
        /// Transitive depth (default 2)
        #[arg(long, default_value = "2")]
        depth: usize,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Most connected files (in/out degree hotspots)
    Hotspots {
        #[arg(long, default_value = "15")]
        limit: usize,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// LSP definition for FILE:LINE[:COL]
    Definition {
        /// Target as FILE:LINE or FILE:LINE:COL (1-based)
        location: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Run the MCP stdio server (newline-delimited JSON-RPC)
    Mcp,
    /// Installation and configuration health check
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Create the state directory
    Init,
    /// Merge the Syntara MCP entry into OpenCode's opencode.json (no Node needed)
    Install {
        /// OpenCode config directory (default: $OPENCODE_CONFIG_DIR or ~/.config/opencode)
        #[arg(long)]
        config_dir: Option<PathBuf>,
        /// Binary path recorded in the MCP command (default: this executable)
        #[arg(long)]
        bin: Option<PathBuf>,
    },
    /// Print version
    Version,
}

fn print_json(value: &serde_json::Value) -> Result<()> {
    crate::outln!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn resolve(repo: Option<PathBuf>) -> PathBuf {
    match repo {
        Some(p) => {
            if let Ok(v) = std::env::var("SYNTARA_REPO") {
                let _ = v;
            }
            std::env::set_var("SYNTARA_REPO", p.display().to_string());
            index::repo_root()
        }
        None => index::repo_root(),
    }
}

fn run_index(force: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, force)?;
    let stats = index::stats(&idx);
    crate::outln!(
        "indexed {} files, {} symbols from {}",
        stats["files_indexed"],
        stats["symbols"],
        stats["root"]
    );
    Ok(())
}

fn run_symbols(
    query: Option<String>,
    kind: Option<String>,
    file: Option<String>,
    limit: Option<usize>,
    json_out: bool,
    use_lsp: bool,
    repo: Option<PathBuf>,
) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    if use_lsp {
        // Pick the first indexed language whose server is available.
        if let Some(lang) = idx
            .files
            .iter()
            .map(|f| f.language.as_str())
            .find(|l| lsp::spec_for(l).is_some())
            .map(str::to_string)
        {
            if let Some(mut client) = lsp_client_for(&root, &lang) {
                let hits = client.workspace_symbols(query.as_deref().unwrap_or(""))?;
                client.shutdown();
                let needle = query.as_deref().unwrap_or("").to_ascii_lowercase();
                let filtered: Vec<_> = hits
                    .into_iter()
                    .filter(|h| h.name.to_ascii_lowercase().contains(&needle))
                    .take(limit.unwrap_or(50))
                    .collect();
                if !filtered.is_empty() {
                    if json_out {
                        let items: Vec<_> = filtered
                            .iter()
                            .map(|h| json!({"file": h.path, "line": h.line, "kind": h.kind,
                                            "name": h.name, "container": h.container, "source": "lsp"}))
                            .collect();
                        return print_json(&json!({"count": items.len(), "symbols": items}));
                    }
                    crate::outln!("syntara: {} symbol(s) via language server ({})", filtered.len(), lang);
                    for h in &filtered {
                        crate::outln!(
                            "{}:{} {} {}{}",
                            h.path,
                            h.line,
                            h.kind,
                            h.name,
                            h.container.as_ref().map(|c| format!(" (in {})", c)).unwrap_or_default()
                        );
                    }
                    return Ok(());
                }
            }
        }
    }
    let hits = index::find(&idx, query.as_deref().unwrap_or(""), kind.as_deref(), limit.unwrap_or(50));
    let filtered: Vec<_> = hits
        .into_iter()
        .filter(|(f, _)| file.as_deref().map(|pfx| f.path.starts_with(pfx)).unwrap_or(true))
        .collect();
    if json_out {
        let items: Vec<_> = filtered
            .iter()
            .map(|(f, s)| json!({
                "file": f.path, "line": s.line, "kind": s.kind,
                "name": s.name, "parent": s.parent, "signature": s.signature,
                "language": f.language,
            }))
            .collect();
        return print_json(&json!({"count": items.len(), "symbols": items}));
    }
    crate::outln!("syntara: {} symbol(s)", filtered.len());
    for (f, s) in &filtered {
        crate::outln!(
            "{}:{} {} {}{}  |  {}",
            f.path,
            s.line,
            s.kind,
            s.name,
            s.parent.as_ref().map(|p| format!(" (in {})", p)).unwrap_or_default(),
            s.signature
        );
    }
    Ok(())
}

fn read_body(inline: Option<String>, file: Option<PathBuf>, what: &str) -> Result<String> {
    match (inline, file) {
        (Some(t), None) => Ok(t),
        (None, Some(p)) => {
            std::fs::read_to_string(&p).with_context(|| format!("read {} file {}", what, p.display()))
        }
        (None, None) => Err(anyhow!("provide --{} or --{}-file", what, what)),
        (Some(_), Some(_)) => Err(anyhow!("provide only one of --{} and --{}-file", what, what)),
    }
}

fn lsp_client_for(root: &std::path::Path, lang: &str) -> Option<lsp::Client> {
    let spec = lsp::spec_for(lang)?;
    match lsp::Client::start(spec, root) {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("syntara: language server unavailable, using heuristics ({:#})", e);
            None
        }
    }
}

fn name_char_in_def(content: &str, def_line1: usize, name: &str) -> u32 {
    content
        .lines()
        .nth(def_line1 - 1)
        .and_then(|l| l.find(name))
        .map(|i| i as u32)
        .unwrap_or(0)
}

fn run_lsp() -> Result<()> {
    let rows = lsp::status();
    crate::outln!("syntara language servers:");
    for (lang, name, available) in &rows {
        crate::outln!(
            "{}: {} ({})",
            lang,
            name,
            if *available { "available" } else { "not installed; heuristics are used" }
        );
    }
    Ok(())
}

fn run_rename(old: &str, new: &str, apply: bool, force: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let result = edit::rename(&idx, old, new, apply, force)?;
    if result["known_symbol_definitions"].as_u64() == Some(0) {
        crate::outln!(
            "syntara: warning: '{}' is not an indexed symbol; matching identifiers textually",
            old
        );
    }
    if apply {
        crate::outln!("syntara: renamed '{}' to '{}' in {} file(s)", old, new, result["files"]);
    } else {
        crate::outln!("syntara: preview ({} file(s), {} occurrence(s)); pass --apply to write", result["files"], result["occurrences"]);
    }
    let plan = result["plan"].as_array().cloned().unwrap_or_default();
    for p in plan.iter().take(20) {
        crate::outln!(
            "{}: {} occurrence(s)",
            p["file"].as_str().unwrap_or("?"),
            p["changes"]
        );
        for l in p["preview"].as_array().cloned().unwrap_or_default().iter().take(4) {
            crate::outln!("  {}", l.as_str().unwrap_or(""));
        }
    }
    Ok(())
}

fn run_replace(name: &str, body: Option<String>, body_file: Option<PathBuf>, file: Option<&str>, apply: bool, repo: Option<PathBuf>) -> Result<()> {
    let body = read_body(body, body_file, "body")?;
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let result = edit::replace_symbol_body(&idx, name, &body, file, apply)?;
    crate::outln!(
        "syntara: {} body of '{}' in {}{}",
        if apply { "replaced" } else { "preview for replacing" },
        name,
        result["file"].as_str().unwrap_or("?"),
        if apply { "" } else { " (pass --apply to write)" }
    );
    crate::outln!("{}", result["summary"].as_str().unwrap_or(""));
    Ok(())
}

fn run_insert_after(name: &str, text: Option<String>, text_file: Option<PathBuf>, file: Option<&str>, apply: bool, repo: Option<PathBuf>) -> Result<()> {
    let text = read_body(text, text_file, "text")?;
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let result = edit::insert_after_symbol(&idx, name, &text, file, apply)?;
    crate::outln!(
        "syntara: {} {} line(s) after '{}' in {}{}",
        if apply { "inserted" } else { "preview for inserting" },
        result["lines"],
        name,
        result["file"].as_str().unwrap_or("?"),
        if apply { "" } else { " (pass --apply to write)" }
    );
    Ok(())
}

fn run_graph(imports_only: bool, json_out: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let g = graph::build(&idx, !imports_only, util::env_num("SYNTARA_MAX_EDGES", 5000));
    if json_out {
        return print_json(&g.to_json());
    }
    crate::outln!("{}", g.text_summary());
    Ok(())
}

fn run_understand(json_out: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let g = graph::build(&idx, true, util::env_num("SYNTARA_MAX_EDGES", 5000));
    let value = graph::understand(&idx, &g);
    if json_out {
        return print_json(&value);
    }
    crate::outln!("syntara understand: {} nodes, {} edges", value["nodes"], value["edges"]);
    crate::outln!("entry points:");
    for e in value["entry_points"].as_array().cloned().unwrap_or_default().iter().take(6) {
        crate::outln!("  {}", e.as_str().unwrap_or(""));
    }
    crate::outln!("hub files (most depended-upon):");
    for h in value["hub_files"].as_array().cloned().unwrap_or_default().iter().take(5) {
        crate::outln!("  {} <- {} incoming", h["file"].as_str().unwrap_or("?"), h["incoming"]);
    }
    crate::outln!("orphan files: {}", value["orphan_count"]);
    for o in value["orphans"].as_array().cloned().unwrap_or_default().iter().take(6) {
        crate::outln!("  {}", o.as_str().unwrap_or(""));
    }
    Ok(())
}

fn run_visualize(output: Option<PathBuf>, imports_only: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let g = graph::build(&idx, !imports_only, util::env_num("SYNTARA_MAX_EDGES", 5000));
    let html = visualize::render(&g.to_json());
    let path = output.unwrap_or_else(|| root.join("syntara-map.html"));
    util::atomic_write(&path, html.as_bytes())?;
    crate::outln!("wrote {} ({} bytes, offline, open in a browser)", path.display(), html.len());
    Ok(())
}

fn run_impact(file: &str, depth: usize, json_out: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let g = graph::build(&idx, true, util::env_num("SYNTARA_MAX_EDGES", 5000));
    let v = graph::impact(&g, file, depth.clamp(1, 8));
    if json_out { return print_json(&v); }
    if v["found"].as_bool() != Some(true) {
        crate::outln!("syntara impact: {}", v["error"].as_str().unwrap_or("file not found"));
        return Ok(());
    }
    crate::outln!("impact for {} (direct: {}, transitive: {})", v["file"].as_str().unwrap_or(file), v["direct_count"], v["transitive_count"]);
    crate::outln!("direct dependents:");
    for d in v["direct_dependents"].as_array().cloned().unwrap_or_default() {
        crate::outln!("  {} (weight {}, {})", d["file"].as_str().unwrap_or("?"), d["weight"], d["kind"].as_str().unwrap_or("?"));
    }
    for layer in v["layers"].as_array().cloned().unwrap_or_default() {
        let depth = layer["depth"].as_u64().unwrap_or(0);
        let files = layer["files"].as_array().cloned().unwrap_or_default();
        crate::outln!("depth {} ({} files):", depth, files.len());
        for f in files.iter().take(20) { crate::outln!("  {}", f.as_str().unwrap_or("?")); }
    }
    Ok(())
}

fn run_hotspots(limit: usize, json_out: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let g = graph::build(&idx, true, util::env_num("SYNTARA_MAX_EDGES", 5000));
    let v = graph::hotspots(&g, limit.clamp(1, 200));
    if json_out { return print_json(&v); }
    crate::outln!("syntara hotspots (nodes: {}, edges: {})", v["nodes"], v["edges"]);
    crate::outln!("top connected:");
    for r in v["top_connected"].as_array().cloned().unwrap_or_default() {
        crate::outln!("  {}  in={} out={} total={} symbols={}", r["file"].as_str().unwrap_or("?"), r["incoming"], r["outgoing"], r["total"], r["symbols"]);
    }
    Ok(())
}

fn run_definition(location: &str, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let mut parts = location.split(':');
    let file = parts.next().ok_or_else(|| anyhow!("location must be FILE:LINE"))?;
    let line: usize = parts
        .next()
        .ok_or_else(|| anyhow!("location must be FILE:LINE"))?
        .parse()
        .context("parse line number")?;
    let col: usize = parts.next().and_then(|c| c.parse().ok()).unwrap_or(0);
    let full = root.join(file);
    let lang = symbols::language_for(file).unwrap_or("plaintext").to_string();
    let mut client = match lsp_client_for(&root, &lang) {
        Some(c) => c,
        None => {
            crate::outln!("syntara: no language server available for {}", lang);
            return Ok(());
        }
    };
    let locs = client.definition(&full, (line - 1) as u32, col as u32)?;
    client.shutdown();
    if locs.is_empty() {
        crate::outln!("syntara: no definition found for {}", location);
        return Ok(());
    }
    for l in &locs {
        crate::outln!("{}:{}:{}", l.path, l.line, l.character + 1);
    }
    Ok(())
}

fn run_symbol(name: &str, json_out: bool, use_lsp: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    if use_lsp {
        if let Some(def) = index::exact(&idx, name).first() {
            let lang = def.0.language.clone();
            if let Some(mut client) = lsp_client_for(&root, &lang) {
                let hits = client.workspace_symbols(name)?;
                client.shutdown();
                let exact: Vec<_> = hits.into_iter().filter(|h| h.name == name).collect();
                if !exact.is_empty() {
                    if json_out {
                        let items: Vec<_> = exact
                            .iter()
                            .map(|h| json!({"file": h.path, "line": h.line, "kind": h.kind,
                                            "name": h.name, "container": h.container, "source": "lsp"}))
                            .collect();
                        return print_json(&json!({"count": items.len(), "definitions": items}));
                    }
                    crate::outln!("syntara: {} definition(s) of '{}' (language server)", exact.len(), name);
                    for h in &exact {
                        crate::outln!(
                            "{}:{} {} {}{}",
                            h.path,
                            h.line,
                            h.kind,
                            h.name,
                            h.container.as_ref().map(|c| format!(" (in {})", c)).unwrap_or_default()
                        );
                    }
                    return Ok(());
                }
            }
        }
    }
    let hits = index::exact(&idx, name);
    if json_out {
        let items: Vec<_> = hits
            .iter()
            .map(|(f, s)| json!({
                "file": f.path, "line": s.line, "kind": s.kind,
                "name": s.name, "parent": s.parent, "signature": s.signature,
                "language": f.language,
            }))
            .collect();
        return print_json(&json!({"count": items.len(), "definitions": items}));
    }
    if hits.is_empty() {
        crate::outln!("syntara: no symbol named '{}' found", name);
        return Ok(());
    }
    crate::outln!("syntara: {} definition(s) of '{}'", hits.len(), name);
    for (f, s) in &hits {
        crate::outln!(
            "{}:{} {} {}{}  |  {}",
            f.path,
            s.line,
            s.kind,
            s.name,
            s.parent.as_ref().map(|p| format!(" (in {})", p)).unwrap_or_default(),
            s.signature
        );
    }
    Ok(())
}

fn run_refs(name: &str, limit: Option<usize>, json_out: bool, use_lsp: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    if use_lsp {
        if let Some((f, s)) = index::exact(&idx, name).first().cloned() {
            let lang = f.language.clone();
            let full = root.join(&f.path);
            if let Some(mut client) = lsp_client_for(&root, &lang) {
                let col = {
                    let content = std::fs::read_to_string(&full).unwrap_or_default();
                    name_char_in_def(&content, s.line as usize, name)
                };
                let locs = client.references(&full, s.line - 1, col, true)?;
                client.shutdown();
                if json_out {
                    let items: Vec<_> = locs
                        .iter()
                        .map(|l| json!({"file": l.path, "line": l.line, "column": l.character + 1, "source": "lsp"}))
                        .collect();
                    return print_json(&json!({"count": items.len(), "references": items}));
                }
                crate::outln!("syntara: {} reference(s) to '{}' (language server)", locs.len(), name);
                for l in &locs {
                    crate::outln!("{}:{}:{}", l.path, l.line, l.character + 1);
                }
                return Ok(());
            }
        }
    }
    let refs = index::references(&idx, name, limit.unwrap_or(100))?;
    let defs = refs.iter().filter(|r| r.defining).count();
    if json_out {
        let items: Vec<_> = refs
            .iter()
            .map(|r| json!({"file": r.path, "line": r.line, "defining": r.defining, "text": r.text}))
            .collect();
        return print_json(&json!({"count": items.len(), "definitions": defs, "references": items}));
    }
    crate::outln!("syntara: {} reference(s) to '{}' ({} definition line(s))", refs.len(), name, defs);
    for r in &refs {
        crate::outln!(
            "{}:{}{} {}",
            r.path,
            r.line,
            if r.defining { " [definition]" } else { "" },
            r.text
        );
    }
    Ok(())
}

fn run_overview(json_out: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let stats = index::stats(&idx);
    let dirs = index::overview(&idx);
    if json_out {
        let items: Vec<_> = dirs
            .iter()
            .map(|(dir, kinds, files)| json!({"directory": dir, "files": files, "symbols_by_kind": kinds}))
            .collect();
        return print_json(&json!({"stats": stats, "directories": items}));
    }
    crate::outln!(
        "syntara overview: {} files, {} symbols in {}",
        stats["files_indexed"],
        stats["symbols"],
        stats["root"]
    );
    for (dir, kinds, files) in &dirs {
        let kinds_txt = kinds
            .iter()
            .map(|(k, v)| format!("{}={}", k, v))
            .collect::<Vec<_>>()
            .join(", ");
        crate::outln!("{}: {} files [{}]", dir, files, kinds_txt);
    }
    Ok(())
}

fn run_stats(json_out: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let stats = index::stats(&idx);
    if json_out {
        return print_json(&stats);
    }
    crate::outln!("root: {}", stats["root"]);
    crate::outln!("files indexed: {}", stats["files_indexed"]);
    crate::outln!("symbols: {}", stats["symbols"]);
    crate::outln!("index age: {}s", stats["age_seconds"]);
    let langs = stats["by_language"].as_object().cloned().unwrap_or_default();
    let rendered = langs
        .iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join(", ");
    if !rendered.is_empty() {
        crate::outln!("by language: {}", rendered);
    }
    Ok(())
}

fn run_search(query: &str, limit: Option<usize>, json_out: bool, repo: Option<PathBuf>) -> Result<()> {
    let root = resolve(repo);
    let idx = index::ensure(&root, false)?;
    let hits = index::search(&idx, query, limit.unwrap_or(100))?;
    if json_out {
        let items: Vec<_> = hits
            .iter()
            .map(|(p, l, t)| json!({"file": p, "line": l, "text": t}))
            .collect();
        return print_json(&json!({"count": items.len(), "hits": items}));
    }
    crate::outln!("syntara: {} hit(s) for '{}'", hits.len(), query);
    for (p, l, t) in &hits {
        crate::outln!("{}:{} {}", p, l, t);
    }
    Ok(())
}

fn run_doctor(json_out: bool) -> Result<()> {
    let value = index::doctor_value();
    if json_out {
        return print_json(&value);
    }
    crate::outln!("Syntara {}", env!("CARGO_PKG_VERSION"));
    crate::outln!("state directory: {}", value["state_directory"].as_str().unwrap_or(""));
    crate::outln!("state writable: {}", value["state_writable"]);
    crate::outln!("repo root: {}", value["repo_root"].as_str().unwrap_or(""));
    crate::outln!("index present: {}", value["index_present"]);
    crate::outln!("files indexed: {}", value["files_indexed"]);
    crate::outln!("index fresh: {}", value["index_fresh"]);
    Ok(())
}

fn run_init() -> Result<()> {
    ensure_dir(&state_dir()).context("create state directory")?;
    ensure_dir(&state_dir().join("repos")).context("create repos directory")?;
    crate::outln!("state directory ready at {}", state_dir().display());
    Ok(())
}

fn run_install(config_dir: Option<PathBuf>, bin: Option<PathBuf>) -> Result<()> {
    run_init()?;
    let config_dir = config_dir
        .or_else(|| {
            std::env::var_os("OPENCODE_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| util::home_dir().join(".config").join("opencode"));
    ensure_dir(&config_dir)?;
    let config_path = config_dir.join("opencode.json");
    let mut config = if config_path.exists() {
        let bytes = std::fs::read(&config_path)
            .with_context(|| format!("read {}", config_path.display()))?;
        serde_json::from_slice::<serde_json::Value>(&bytes).with_context(|| {
            format!(
                "parse {} as JSON; refusing to overwrite a malformed config",
                config_path.display()
            )
        })?
    } else {
        json!({})
    };
    if !config.is_object() {
        anyhow::bail!(
            "{} is not a JSON object; refusing to overwrite",
            config_path.display()
        );
    }
    let binary = match bin {
        Some(p) => p,
        None => std::env::current_exe().context("resolve current executable")?,
    };
    let binary = if binary.is_absolute() {
        binary
    } else {
        std::env::current_dir()?.join(binary)
    };
    let root = config.as_object_mut().unwrap();
    if !root.get("mcp").map(serde_json::Value::is_object).unwrap_or(false) {
        root.insert("mcp".to_string(), json!({}));
    }
    root.get_mut("mcp")
        .and_then(serde_json::Value::as_object_mut)
        .unwrap()
        .insert(
            "syntara".to_string(),
            json!({
                "type": "local",
                "command": [binary.to_string_lossy(), "mcp"]
            }),
        );
    util::write_json(&config_path, &config)?;
    crate::outln!(
        "syntara: registered mcp.syntara -> {} in {}",
        binary.display(),
        config_path.display()
    );
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    let result: Result<()> = match cli.command {
        Commands::Index { force, repo } => run_index(force, repo),
        Commands::Symbols { query, kind, file, limit, json, lsp, repo } => {
            run_symbols(query, kind, file, limit, json, lsp, repo)
        }
        Commands::Symbol { name, json, lsp, repo } => run_symbol(&name, json, lsp, repo),
        Commands::Refs { name, limit, json, lsp, repo } => run_refs(&name, limit, json, lsp, repo),
        Commands::Overview { json, repo } => run_overview(json, repo),
        Commands::Stats { json, repo } => run_stats(json, repo),
        Commands::Search { query, limit, json, repo } => run_search(&query, limit, json, repo),
        Commands::Lsp => run_lsp(),
        Commands::Rename { old, new, apply, force, repo } => {
            run_rename(&old, &new, apply, force, repo)
        }
        Commands::Replace { name, body, body_file, file, apply, repo } => {
            run_replace(&name, body, body_file, file.as_deref(), apply, repo)
        }
        Commands::InsertAfter { name, text, text_file, file, apply, repo } => {
            run_insert_after(&name, text, text_file, file.as_deref(), apply, repo)
        }
        Commands::Graph { imports_only, json, repo } => run_graph(imports_only, json, repo),
        Commands::Understand { json, repo } => run_understand(json, repo),
        Commands::Visualize { output, imports_only, repo } => run_visualize(output, imports_only, repo),
        Commands::Impact { file, depth, json, repo } => run_impact(&file, depth, json, repo),
        Commands::Hotspots { limit, json, repo } => run_hotspots(limit, json, repo),
        Commands::Definition { location, repo } => run_definition(&location, repo),
        Commands::Mcp => {
            let code = mcp::run();
            std::process::exit(code);
        }
        Commands::Doctor { json } => run_doctor(json),
        Commands::Init => run_init(),
        Commands::Install { config_dir, bin } => run_install(config_dir, bin),
        Commands::Version => {
            crate::outln!("syntara {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
    };
    if let Err(error) = result {
        eprintln!("syntara: {:#}", error);
        std::process::exit(1);
    }
}
