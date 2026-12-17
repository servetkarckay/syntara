//! Deterministic, dependency-free symbol extraction for the languages the
//! scanner recognizes. This is the heuristic replacement for Serena's
//! language servers: it recovers the navigation primitives (symbols with
//! kinds, nesting parents and definition lines) without external tooling.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Symbol {
    pub name: String,
    pub kind: String,
    pub line: u32,
    pub parent: Option<String>,
    pub signature: String,
}

pub fn language_for(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = match name.rsplit_once('.') {
        Some((_, e)) => e.to_ascii_lowercase(),
        None => return None,
    };
    match ext.as_str() {
        "py" | "pyi" => Some("python"),
        "rs" => Some("rust"),
        "go" => Some("go"),
        "ts" | "tsx" | "mts" | "cts" => Some("typescript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "java" => Some("java"),
        "cs" => Some("csharp"),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Some("c-family"),
        "rb" => Some("ruby"),
        "kt" | "kts" => Some("kotlin"),
        "swift" => Some("swift"),
        "php" => Some("php"),
        _ => None,
    }
}

/// Directories never indexed; matched against any path component.
pub fn is_ignored_dir(component: &str) -> bool {
    matches!(
        component,
        ".git"
            | ".hg"
            | ".svn"
            | ".syntara"
            | ".cargo"
            | ".rustup"
            | ".npm"
            | ".cache"
            | ".local"
            | ".config"
            | ".opencode"
            | ".claude"
            | ".codex"
            | ".cursor"
            | ".vscode"
            | ".vscode-server"
            | ".vscode-insiders"
            | ".vscodium"
            | "node_modules"
            | "vendor"
            | "target"
            | "dist"
            | "build"
            | "out"
            | "__pycache__"
            | ".venv"
            | "venv"
            | ".tox"
            | ".mypy_cache"
            | ".pytest_cache"
            | "coverage"
            | ".next"
            | ".nuxt"
            | ".turbo"
            | "Pods"
            | "DerivedData"
    )
}

fn trim_signature(line: &str) -> String {
    let t = line.trim();
    if t.chars().count() > 200 {
        t.chars().take(200).collect::<String>() + "..."
    } else {
        t.to_string()
    }
}

/// Brace/quote/comment state machine shared by brace-delimited languages.
/// Scope labels are stored with the depth of their BODY (depth right after
/// the opening brace is consumed).
struct BraceTracker {
    depth: i32,
    in_string: Option<char>,
    in_line_comment: bool,
    in_block_comment: bool,
    scopes: Vec<(i32, String)>,
}

impl BraceTracker {
    fn new() -> Self {
        Self {
            depth: 0,
            in_string: None,
            in_line_comment: false,
            in_block_comment: false,
            scopes: Vec::new(),
        }
    }

    fn feed(&mut self, line: &str) {
        self.in_line_comment = false;
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let next = chars.get(i + 1).copied();
            if self.in_line_comment {
                break;
            }
            if self.in_block_comment {
                if c == '*' && next == Some('/') {
                    self.in_block_comment = false;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(q) = self.in_string {
                if c == '\\' {
                    i += 2;
                    continue;
                }
                if c == q {
                    self.in_string = None;
                }
                i += 1;
                continue;
            }
            if c == '/' && next == Some('/') {
                self.in_line_comment = true;
                break;
            }
            if c == '/' && next == Some('*') {
                self.in_block_comment = true;
                i += 2;
                continue;
            }
            if c == '"' || c == '\'' || c == '`' {
                self.in_string = Some(c);
                i += 1;
                continue;
            }
            if c == '{' {
                self.depth += 1;
            } else if c == '}' {
                self.depth -= 1;
                while let Some((body, _)) = self.scopes.last() {
                    if *body > self.depth {
                        self.scopes.pop();
                    } else {
                        break;
                    }
                }
            }
            i += 1;
        }
    }

    /// Register a scope whose body starts at the current depth + 1 (i.e. the
    /// depth after its opening brace is consumed).
    fn open_scope(&mut self, label: String) {
        self.scopes.push((self.depth + 1, label));
    }

    /// Innermost enclosing scope for a symbol declared at the current depth.
    fn parent(&self) -> Option<String> {
        self.scopes
            .iter()
            .rev()
            .find(|(body, _)| *body == self.depth)
            .map(|(_, label)| label.clone())
    }
}

fn is_code(line: &str) -> bool {
    let t = line.trim_start();
    !(t.is_empty() || t.starts_with("//") || t.starts_with('#') || t.starts_with("--"))
}

fn push(out: &mut Vec<Symbol>, name: String, kind: &str, line: u32, parent: Option<String>, line_text: &str) {
    if name.is_empty() {
        return;
    }
    out.push(Symbol {
        name,
        kind: kind.to_string(),
        line,
        parent,
        signature: trim_signature(line_text),
    });
}

fn word_after(rest: &str) -> Option<String> {
    rest.trim_start()
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .map(|w| w.to_string())
}

fn ident_after(rest: &str) -> Option<String> {
    rest.trim_start()
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .next()
        .map(|w| w.to_string())
}

fn strip_pub(s: &str) -> &str {
    let mut s = s.trim_start();
    if let Some(rest) = s.strip_prefix("pub(crate) ") {
        s = rest.trim_start();
    } else if let Some(rest) = s.strip_prefix("pub ") {
        s = rest.trim_start();
    } else if s == "pub" {
        s = "";
    }
    s
}

fn extract_python(content: &str, out: &mut Vec<Symbol>) {
    let mut stack: Vec<(usize, String)> = Vec::new();
    for (i, raw) in content.lines().enumerate() {
        let line_no = (i + 1) as u32;
        if !is_code(raw) {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        let t = raw.trim();
        while let Some((top, _)) = stack.last() {
            if *top >= indent {
                stack.pop();
            } else {
                break;
            }
        }
        let parent = stack.last().map(|(_, n)| n.clone());
        let body = t
            .strip_prefix("async def ")
            .map(|r| ("function_or_method", r))
            .or_else(|| t.strip_prefix("def ").map(|r| ("function_or_method", r)))
            .or_else(|| t.strip_prefix("class ").map(|r| ("class", r)));
        if let Some((_, rest)) = body {
            if let Some(name) = word_after(rest) {
                let kind = if t.starts_with("class") {
                    "class"
                } else if parent.is_some() {
                    "method"
                } else {
                    "function"
                };
                push(out, name.clone(), kind, line_no, parent, raw);
                stack.push((indent, name));
            }
        }
    }
}

fn scope_label(line: &str, lang: &str) -> Option<String> {
    let t = line.trim_start();
    let mut s = t;
    for prefix in ["export default ", "export ", "pub(crate) ", "pub ", "declare ", "abstract ", "final ", "static ", "sealed "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
        }
    }
    let keywords: &[(&str, &str)] = match lang {
        "rust" => &[("impl ", "impl"), ("struct ", "struct"), ("enum ", "enum"), ("trait ", "trait"), ("mod ", "module"), ("union ", "union")],
        "go" => &[("type ", "type")],
        "java" | "csharp" => &[("class ", "class"), ("interface ", "interface"), ("enum ", "enum"), ("record ", "record")],
        "typescript" | "javascript" => &[("class ", "class"), ("interface ", "interface")],
        "c-family" => &[("struct ", "struct"), ("class ", "class"), ("enum ", "enum"), ("union ", "union"), ("namespace ", "namespace")],
        "kotlin" | "swift" | "php" | "ruby" => &[("class ", "class"), ("struct ", "struct"), ("interface ", "interface"), ("module ", "module")],
        _ => return None,
    };
    for (kw, kind) in keywords {
        if let Some(rest) = s.strip_prefix(kw) {
            // Rust `impl Trait for Type` -> label Type.
            let rest = if *kind == "impl" {
                let inner = rest.trim_start();
                let inner = if let Some(stripped) = inner.strip_prefix('<') {
                    match stripped.find("> ") {
                        Some(pos) => &stripped[pos + 1..],
                        None => inner,
                    }
                } else {
                    inner
                };
                inner.split(" for ").next().unwrap_or(inner).trim()
            } else {
                rest.trim_start()
            };
            if let Some(name) = rest.split_whitespace().next() {
                let name = name.trim_end_matches(['<', '{', ';', ',']);
                if !name.is_empty() && name != "=" {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

fn extract_rust_line(t: &str, raw: &str, parent: Option<&str>, line_no: u32, out: &mut Vec<Symbol>) {
    let p = parent.map(str::to_string);
    let stripped = strip_pub(t);
    let stripped = stripped.strip_prefix("async ").unwrap_or(stripped).trim_start();
    if let Some(rest) = stripped.strip_prefix("fn ") {
        if let Some(name) = word_after(rest) {
            let kind = if p.is_some() { "method" } else { "function" };
            push(out, name, kind, line_no, p, raw);
        }
    } else if let Some(rest) = stripped.strip_prefix("struct ") {
        if let Some(name) = rest.trim_start().split_whitespace().next() {
            push(out, name.trim_end_matches(['<', '{', ';', ',']).to_string(), "struct", line_no, p, raw);
        }
    } else if let Some(rest) = stripped.strip_prefix("enum ") {
        if let Some(name) = rest.trim_start().split_whitespace().next() {
            push(out, name.trim_end_matches(['<', '{']).to_string(), "enum", line_no, p, raw);
        }
    } else if let Some(rest) = stripped.strip_prefix("trait ") {
        if let Some(name) = rest.trim_start().split_whitespace().next() {
            push(out, name.trim_end_matches(['<', '{']).to_string(), "trait", line_no, p, raw);
        }
    } else if let Some(rest) = stripped.strip_prefix("mod ") {
        if let Some(name) = rest.trim_start().split_whitespace().next() {
            push(out, name.trim_end_matches(['{', ';']).to_string(), "module", line_no, p, raw);
        }
    } else if let Some(rest) = stripped.strip_prefix("impl") {
        let inner = rest.trim_start();
        let inner = if let Some(stripped2) = inner.strip_prefix('<') {
            match stripped2.find("> ") {
                Some(pos) => &stripped2[pos + 1..],
                None => inner,
            }
        } else {
            inner
        };
        let name = inner
            .split(" for ")
            .next()
            .unwrap_or(inner)
            .trim()
            .trim_end_matches('{')
            .trim()
            .split_whitespace()
            .last()
            .unwrap_or("")
            .to_string();
        if !name.is_empty() {
            push(out, name, "impl", line_no, None, raw);
        }
    }
}

fn extract_go_line(t: &str, raw: &str, parent: Option<&str>, line_no: u32, out: &mut Vec<Symbol>) {
    let p = parent.map(str::to_string);
    if let Some(rest) = t.strip_prefix("func ") {
        let rest = rest.trim_start();
        if rest.starts_with('(') {
            if let Some(close) = rest.find(')') {
                let after = rest[close + 1..].trim_start();
                if let Some(name) = word_after(after) {
                    let recv = rest[1..close]
                        .split_whitespace()
                        .last()
                        .unwrap_or("")
                        .trim_start_matches('*')
                        .to_string();
                    push(out, name, "method", line_no, Some(recv), raw);
                    return;
                }
            }
        } else if let Some(name) = word_after(rest) {
            push(out, name, "function", line_no, p, raw);
        }
    } else if let Some(rest) = t.strip_prefix("type ") {
        let rest = rest.trim_start();
        if let Some(name) = rest.split_whitespace().next() {
            let kind = if rest.contains("interface") {
                "interface"
            } else if rest.contains("struct") {
                "struct"
            } else {
                "type"
            };
            push(out, name.trim_end_matches('{').to_string(), kind, line_no, p, raw);
        }
    } else if let Some(rest) = t.strip_prefix("package ") {
        if let Some(name) = rest.trim().split_whitespace().next() {
            push(out, name.to_string(), "package", line_no, None, raw);
        }
    }
}

fn extract_ts_line(t: &str, raw: &str, parent: Option<&str>, _lang: &str, line_no: u32, out: &mut Vec<Symbol>) {
    let p = parent.map(str::to_string);
    let mut s = t;
    for prefix in ["export default ", "export ", "declare ", "abstract ", "async "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
        }
    }
    if let Some(rest) = s.strip_prefix("function") {
        let rest = rest.trim_start().trim_start_matches('*').trim_start();
        if let Some(name) = ident_after(rest) {
            if !name.is_empty() && !name.starts_with('(') {
                let kind = if p.is_some() { "method" } else { "function" };
                push(out, name, kind, line_no, p, raw);
            }
        }
    } else if let Some(rest) = s.strip_prefix("class ") {
        if let Some(name) = ident_after(rest) {
            push(out, name, "class", line_no, p, raw);
        }
    } else if let Some(rest) = s.strip_prefix("interface ") {
        if let Some(name) = ident_after(rest) {
            push(out, name, "interface", line_no, p, raw);
        }
    } else if let Some(rest) = s.strip_prefix("type ") {
        let rest = rest.trim_start();
        if let Some(name) = ident_after(rest) {
            if rest.get(name.len()..).map(|r| r.trim_start().starts_with('=')).unwrap_or(false) {
                push(out, name, "type", line_no, p, raw);
            }
        }
    } else if !s.starts_with("//") {
        for kw in ["const", "let", "var"] {
            if let Some(rest) = s.strip_prefix(kw) {
                let rest = rest.trim_start();
                if let Some(name) = ident_after(rest) {
                    let after = rest.get(name.len()..).unwrap_or("").trim_start();
                    let is_fn = after.starts_with("= (")
                        || after.starts_with("=async (")
                        || after.starts_with("= async (")
                        || after.starts_with("= function");
                    let is_class = after.starts_with("= class");
                    if is_fn {
                        let kind = if p.is_some() { "method" } else { "function" };
                        push(out, name, kind, line_no, p, raw);
                    } else if is_class {
                        push(out, name, "class", line_no, p, raw);
                    }
                }
                break;
            }
        }
    }
}

const JVM_BLOCKED: [&str; 9] = ["if", "for", "while", "switch", "catch", "return", "new", "do", "throw"];

fn extract_jvm_line(t: &str, raw: &str, parent: Option<&str>, lang: &str, line_no: u32, out: &mut Vec<Symbol>) {
    let p = parent.map(str::to_string);
    let mut s = t;
    loop {
        let mut changed = false;
        for prefix in ["public ", "private ", "protected ", "static ", "final ", "abstract ", "sealed ", "override ", "virtual ", "async ", "synchronized ", "suspend "] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let _ = lang;
    if let Some(rest) = s.strip_prefix("class ") {
        if let Some(name) = word_after(rest) {
            push(out, name, "class", line_no, p, raw);
        }
    } else if let Some(rest) = s.strip_prefix("interface ") {
        if let Some(name) = word_after(rest) {
            push(out, name, "interface", line_no, p, raw);
        }
    } else if let Some(rest) = s.strip_prefix("enum ") {
        if let Some(name) = word_after(rest) {
            push(out, name, "enum", line_no, p, raw);
        }
    } else if let Some(rest) = s.strip_prefix("record ") {
        if let Some(name) = word_after(rest) {
            push(out, name, "record", line_no, p, raw);
        }
    } else if s.contains('(') && !s.starts_with("@") {
        if let Some(paren) = s.find('(') {
            let head = &s[..paren];
            if let Some(name) = head.split_whitespace().last().map(|w| w.trim_start_matches('*').to_string()) {
                let valid = !name.is_empty()
                    && name
                        .chars()
                        .next()
                        .map(|c| c.is_alphabetic() || c == '_')
                        .unwrap_or(false)
                    && !JVM_BLOCKED.contains(&name.as_str());
                if valid {
                    let kind = if p.is_some() { "method" } else { "function" };
                    push(out, name, kind, line_no, p, raw);
                }
            }
        }
    }
}

fn extract_c_line(t: &str, raw: &str, parent: Option<&str>, line_no: u32, out: &mut Vec<Symbol>) {
    let p = parent.map(str::to_string);
    let s = t.trim_start();
    for (kw, kind) in [("struct ", "struct"), ("class ", "class"), ("enum ", "enum"), ("union ", "union"), ("namespace ", "namespace")] {
        if let Some(rest) = s.strip_prefix(kw) {
            if let Some(name) = word_after(rest) {
                if !name.is_empty() && name != "{" {
                    push(out, name, kind, line_no, p, raw);
                    return;
                }
            }
        }
    }
    if s.starts_with("typedef ") || s.starts_with("return ") || s.starts_with('#') {
        return;
    }
    if s.contains('(') && (s.contains(") {") || s.ends_with('{') || s.ends_with(';')) {
        if let Some(paren) = s.find('(') {
            let head = &s[..paren];
            let head = head
                .trim_start_matches("static ")
                .trim_start_matches("inline ")
                .trim_start_matches("const ")
                .trim_start_matches("virtual ")
                .trim_start_matches("extern ");
            if let Some(name) = head.split_whitespace().last().map(|w| w.trim_start_matches('*').to_string()) {
                let valid = !name.is_empty()
                    && name
                        .chars()
                        .next()
                        .map(|c| c.is_alphabetic() || c == '_' || c == '~')
                        .unwrap_or(false)
                    && !matches!(name.as_str(), "if" | "for" | "while" | "switch" | "return" | "sizeof");
                if valid {
                    let kind = if name.starts_with('~') || p.is_some() { "method" } else { "function" };
                    push(out, name, kind, line_no, p, raw);
                }
            }
        }
    }
}

fn extract_light_line(t: &str, raw: &str, parent: Option<&str>, lang: &str, line_no: u32, out: &mut Vec<Symbol>) {
    let p = parent.map(str::to_string);
    let mut s = t.trim_start();
    loop {
        let mut changed = false;
        for prefix in ["public ", "private ", "internal ", "protected ", "static ", "final ", "suspend ", "open ", "override ", "abstract "] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let fn_keyword = match lang {
        "ruby" => "def ",
        "kotlin" => "fun ",
        "swift" => "func ",
        "php" => "function ",
        _ => return,
    };
    if let Some(rest) = s.strip_prefix(fn_keyword) {
        if let Some(name) = rest
            .trim_start()
            .split('(')
            .next()
            .map(str::trim)
            .map(|w| w.split_whitespace().next().unwrap_or("").to_string())
        {
            if !name.is_empty() {
                let kind = if p.is_some() { "method" } else { "function" };
                push(out, name, kind, line_no, p, raw);
            }
        }
    } else if let Some(rest) = s.strip_prefix("class ") {
        if let Some(name) = rest.trim_start().split_whitespace().next() {
            push(out, name.trim_end_matches('{').to_string(), "class", line_no, p, raw);
        }
    } else if let Some(rest) = s.strip_prefix("struct ") {
        if let Some(name) = rest.trim_start().split_whitespace().next() {
            push(out, name.trim_end_matches('{').to_string(), "struct", line_no, p, raw);
        }
    } else if let Some(rest) = s.strip_prefix("module ") {
        if let Some(name) = rest.trim_start().split_whitespace().next() {
            push(out, name.to_string(), "module", line_no, p, raw);
        }
    } else if let Some(rest) = s.strip_prefix("interface ") {
        if let Some(name) = rest.trim_start().split_whitespace().next() {
            push(out, name.trim_end_matches('{').to_string(), "interface", line_no, p, raw);
        }
    }
}

fn extract_braced(content: &str, lang: &str, out: &mut Vec<Symbol>) {
    let mut tracker = BraceTracker::new();
    for (i, raw) in content.lines().enumerate() {
        let line_no = (i + 1) as u32;
        let parent = tracker.parent();
        if is_code(raw) {
            let t = raw.trim_start();
            match lang {
                "rust" => extract_rust_line(t, raw, parent.as_deref(), line_no, out),
                "go" => extract_go_line(t, raw, parent.as_deref(), line_no, out),
                "typescript" | "javascript" => extract_ts_line(t, raw, parent.as_deref(), lang, line_no, out),
                "java" | "csharp" => extract_jvm_line(t, raw, parent.as_deref(), lang, line_no, out),
                "c-family" => extract_c_line(t, raw, parent.as_deref(), line_no, out),
                _ => extract_light_line(t, raw, parent.as_deref(), lang, line_no, out),
            }
        }
        // Register the enclosing scope for symbols declared inside its body.
        // Skip declarations that clearly end without a body (`struct X;`).
        let ends_without_body = raw.trim_end().ends_with(';');
        if !ends_without_body {
            if let Some(label) = scope_label(raw, lang) {
                tracker.open_scope(label);
            }
        }
        tracker.feed(raw);
    }
}

/// Extract symbols from one source file. Line numbers are 1-based.
pub fn extract(content: &str, lang: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    match lang {
        "python" => extract_python(content, &mut out),
        _ => extract_braced(content, lang, &mut out),
    }
    out.sort_by_key(|s| (s.line, s.name.clone()));
    out
}
