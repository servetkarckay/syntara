//! Symbol-scoped editing primitives, the Rust reimplementation of Serena's
//! edit abstractions: rename across the repository, replace a symbol body
//! keeping its signature, and insert after a symbol block. Every operation
//! is preview-only until `--apply` is passed.

use crate::index::Index;
use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde_json::json;
use std::fs;
use std::path::Path;

pub struct EditPlan {
    pub file: String,
    pub changes: usize,
    pub preview: Vec<String>,
}

/// 0-based location of a symbol block in a file.
pub struct Block {
    pub def_line: usize,
    pub sig_end: usize,
    pub body_end_excl: usize,
}


fn braces_delta(line: &str) -> i64 {
    let mut depth: i64 = 0;
    let mut in_string: Option<char> = None;
    let mut in_block = false;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let n = chars.get(i + 1).copied();
        if in_block {
            if c == '*' && n == Some('/') {
                in_block = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(q) = in_string {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == q {
                in_string = None;
            }
            i += 1;
            continue;
        }
        if c == '/' && n == Some('/') {
            break;
        }
        if c == '/' && n == Some('*') {
            in_block = true;
            i += 2;
            continue;
        }
        if c == '"' || c == '\'' || c == '`' {
            in_string = Some(c);
            i += 1;
            continue;
        }
        if c == '{' {
            depth += 1;
        } else if c == '}' {
            depth -= 1;
        }
        i += 1;
    }
    depth
}

/// Locate the block of the definition at `def_line0` (0-based).
pub fn find_block(content: &str, lang: &str, def_line0: usize) -> Option<Block> {
    let lines: Vec<&str> = content.lines().collect();
    if def_line0 >= lines.len() {
        return None;
    }
    if lang == "python" {
        let def_indent = lines[def_line0].len() - lines[def_line0].trim_start().len();
        let mut body_end = def_line0 + 1;
        for (i, line) in lines.iter().enumerate().skip(def_line0 + 1) {
            if line.trim().is_empty() {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            if indent > def_indent {
                body_end = i + 1;
            } else {
                break;
            }
        }
        return Some(Block {
            def_line: def_line0,
            sig_end: def_line0,
            body_end_excl: body_end,
        });
    }
    let mut running: i64 = 0;
    let mut opened = false;
    let mut open_base: i64 = 0;
    let mut sig_end = def_line0;
    let mut body_end_excl = def_line0 + 1;
    for i in def_line0..lines.len() {
        let delta = braces_delta(lines[i]);
        if !opened {
            if lines[i].contains('{') {
                opened = true;
                open_base = running;
                sig_end = i;
                running += delta;
                if running <= open_base {
                    return Some(Block {
                        def_line: def_line0,
                        sig_end: i,
                        body_end_excl: i + 1,
                    });
                }
            } else {
                sig_end = i;
                body_end_excl = i + 1;
            }
        } else {
            running += delta;
            if running <= open_base {
                body_end_excl = i + 1;
                break;
            }
        }
    }
    if opened {
        Some(Block {
            def_line: def_line0,
            sig_end,
            body_end_excl,
        })
    } else {
        None
    }
}

fn resolve_definition(index: &Index, name: &str, file_filter: Option<&str>) -> Result<(String, usize, String)> {
    let hits: Vec<_> = crate::index::exact(index, name);
    let hits: Vec<_> = hits
        .into_iter()
        .filter(|(f, _)| file_filter.map(|pfx| f.path.starts_with(pfx)).unwrap_or(true))
        .collect();
    match hits.len() {
        0 => bail!("syntara: no definition of '{}' found in the index; run `syntara index` first", name),
        1 => {
            let (f, s) = hits[0];
            Ok((f.path.clone(), s.line as usize, f.language.clone()))
        }
        _ => {
            let list: Vec<String> = hits
                .iter()
                .take(8)
                .map(|(f, s)| format!("{}:{} ({})", f.path, s.line, s.kind))
                .collect();
            bail!(
                "syntara: '{}' is ambiguous ({} definitions). Narrow with --file: {}",
                name,
                hits.len(),
                list.join(", ")
            )
        }
    }
}

fn valid_ident(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric() || c == '_')
}

pub fn rename(
    index: &Index,
    old: &str,
    new: &str,
    apply: bool,
    force: bool,
) -> Result<serde_json::Value> {
    if old == new {
        bail!("old and new name are identical");
    }
    if !valid_ident(old) || !valid_ident(new) {
        bail!(
            "syntara: rename requires identifier names (start with a letter or '_', then letters, digits or '_')"
        );
    }
    let old_defs = crate::index::exact(index, old).len();
    let new_defs = crate::index::exact(index, new);
    if !new_defs.is_empty() && !force {
        bail!(
            "syntara: target name '{}' already exists as a symbol ({} definition(s)); choose another name or pass --force",
            new,
            new_defs.len()
        );
    }
    let re = Regex::new(&format!(r"\b{}\b", regex::escape(old))).unwrap();
    let root = Path::new(&index.root);
    let mut plans: Vec<EditPlan> = Vec::new();
    for entry in &index.files {
        let full = root.join(&entry.path);
        let Ok(content) = fs::read_to_string(&full) else {
            continue;
        };
        let count = re.find_iter(&content).count();
        if count == 0 {
            continue;
        }
        let mut preview = Vec::new();
        for (i, l) in content.lines().enumerate() {
            if re.is_match(l) {
                let before = l.trim();
                let after = re.replace_all(before, new);
                preview.push(format!("{}:{} - {}", entry.path, i + 1, before));
                preview.push(format!("{}:{} + {}", entry.path, i + 1, after.trim()));
                if preview.len() >= 6 {
                    break;
                }
            }
        }
        plans.push(EditPlan {
            file: entry.path.clone(),
            changes: count,
            preview,
        });
    }
    if plans.is_empty() {
        bail!("syntara: no occurrences of '{}' found in indexed files", old);
    }
    let total: usize = plans.iter().map(|p| p.changes).sum();
    if apply {
        for plan in &plans {
            let full = root.join(&plan.file);
            let content = fs::read_to_string(&full)?;
            let updated = re.replace_all(&content, new).into_owned();
            crate::util::atomic_write(&full, updated.as_bytes())?;
        }
    }
    Ok(json!({
        "old": old,
        "new": new,
        "applied": apply,
        "known_symbol_definitions": old_defs,
        "target_collisions": new_defs.len(),
        "files": plans.len(),
        "occurrences": total,
        "plan": plans.iter().map(|p| json!({
            "file": p.file, "changes": p.changes, "preview": p.preview,
        })).collect::<Vec<_>>(),
    }))
}

pub fn replace_symbol_body(
    index: &Index,
    name: &str,
    body: &str,
    file_filter: Option<&str>,
    apply: bool,
) -> Result<serde_json::Value> {
    let (file, def_line, lang) = resolve_definition(index, name, file_filter)?;
    let root = Path::new(&index.root);
    let full = root.join(&file);
    let content = fs::read_to_string(&full)?;
    let block = find_block(&content, &lang, def_line - 1)
        .ok_or_else(|| anyhow!("could not locate the block of '{}' in {}", name, file))?;
    let lines: Vec<&str> = content.lines().collect();
    let body_lines: Vec<&str> = body.lines().collect();
    let mut new_content;
    let summary;
    let lang = lang.as_str();
    if lang == "python" {
        summary = format!(
            "python block {}..{} replaced with {} line(s)",
            block.def_line + 1,
            block.body_end_excl,
            body_lines.len()
        );
        new_content = String::new();
        for l in lines.iter().take(block.sig_end + 1) {
            new_content.push_str(l);
            new_content.push('\n');
        }
        for l in &body_lines {
            new_content.push_str(l);
            new_content.push('\n');
        }
        for l in lines.iter().skip(block.body_end_excl) {
            new_content.push_str(l);
            new_content.push('\n');
        }
    } else if block.body_end_excl == block.sig_end + 1 {
        // One-liner: keep text before the first '{' and from the last '}'.
        let line = lines[block.sig_end];
        let open = line.find('{').ok_or_else(|| anyhow!("no opening brace"))?;
        let close = line.rfind('}').ok_or_else(|| anyhow!("no closing brace"))?;
        if close < open {
            bail!("malformed one-liner block in {}", file);
        }
        let prefix = line[..=open].trim_end();
        // suffix starts at the closing brace and runs to end of line.
        let suffix_rest: String = line[close..].to_string();
        new_content = String::new();
        for l in lines.iter().take(block.sig_end) {
            new_content.push_str(l);
            new_content.push('\n');
        }
        if body_lines.len() <= 1 {
            let body_text = body.trim();
            if body_text.is_empty() {
                new_content.push_str(prefix);
                new_content.push_str(&suffix_rest);
            } else {
                new_content.push_str(prefix);
                new_content.push(' ');
                new_content.push_str(body_text);
                if suffix_rest.starts_with('}') {
                    new_content.push(' ');
                }
                new_content.push_str(&suffix_rest);
            }
        } else {
            let indent = line.len() - line.trim_start().len();
            new_content.push_str(prefix);
            new_content.push('\n');
            for l in &body_lines {
                for _ in 0..indent {
                    new_content.push(' ');
                }
                new_content.push_str(l);
                new_content.push('\n');
            }
            new_content.push('}');
            new_content.push_str(&suffix_rest);
        }
        new_content.push('\n');
        for l in lines.iter().skip(block.body_end_excl) {
            new_content.push_str(l);
            new_content.push('\n');
        }
        summary = format!("one-liner at line {} replaced", block.sig_end + 1);
    } else {
        // Multi-line: head up to and including the '{' line, new body, then
        // the original closing line.
        new_content = String::new();
        for l in lines.iter().take(block.sig_end + 1) {
            new_content.push_str(l);
            new_content.push('\n');
        }
        for l in &body_lines {
            new_content.push_str(l);
            new_content.push('\n');
        }
        for l in lines.iter().skip(block.body_end_excl - 1) {
            new_content.push_str(l);
            new_content.push('\n');
        }
        summary = format!(
            "block lines {}..{} replaced with {} line(s)",
            block.sig_end + 2,
            block.body_end_excl,
            body_lines.len()
        );
    }
    if content.ends_with('\n') && !new_content.ends_with('\n') {
        new_content.push('\n');
    }
    if apply {
        crate::util::atomic_write(&full, new_content.as_bytes())?;
    }
    Ok(json!({
        "name": name,
        "file": file,
        "applied": apply,
        "summary": summary,
    }))
}

pub fn insert_after_symbol(
    index: &Index,
    name: &str,
    text: &str,
    file_filter: Option<&str>,
    apply: bool,
) -> Result<serde_json::Value> {
    let (file, def_line, lang) = resolve_definition(index, name, file_filter)?;
    let root = Path::new(&index.root);
    let full = root.join(&file);
    let content = fs::read_to_string(&full)?;
    let block = find_block(&content, &lang, def_line - 1)
        .ok_or_else(|| anyhow!("could not locate the block of '{}' in {}", name, file))?;
    let lines: Vec<&str> = content.lines().collect();
    let insert_lines: Vec<&str> = text.lines().collect();
    let mut new_content = String::new();
    for l in lines.iter().take(block.body_end_excl) {
        new_content.push_str(l);
        new_content.push('\n');
    }
    for l in &insert_lines {
        new_content.push_str(l);
        new_content.push('\n');
    }
    for l in lines.iter().skip(block.body_end_excl) {
        new_content.push_str(l);
        new_content.push('\n');
    }
    if content.ends_with('\n') && !new_content.ends_with('\n') {
        new_content.push('\n');
    }
    if apply {
        crate::util::atomic_write(&full, new_content.as_bytes())?;
    }
    Ok(json!({
        "name": name,
        "file": file,
        "inserted_after_line": block.body_end_excl,
        "lines": insert_lines.len(),
        "applied": apply,
    }))
}
