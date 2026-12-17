use crate::symbols::{self, Symbol};
use crate::util;
use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub language: String,
    pub symbols: Vec<Symbol>,
    /// File modification time (seconds since epoch) and size, used by
    /// incremental refresh to skip re-extracting unchanged files.
    #[serde(default)]
    pub mtime: i64,
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Index {
    pub root: String,
    pub generated_at: i64,
    pub files: Vec<FileEntry>,
}

pub fn repo_root() -> PathBuf {
    if let Ok(v) = std::env::var("SYNTARA_REPO") {
        if !v.trim().is_empty() {
            return PathBuf::from(v.trim());
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn repo_key(root: &Path) -> String {
    util::sha256_hex(root.canonicalize().unwrap_or_else(|_| root.to_path_buf()).to_string_lossy().as_bytes())
        [..24]
        .to_string()
}

pub fn index_path(root: &Path) -> PathBuf {
    util::state_dir().join("repos").join(format!("{}.json", repo_key(root)))
}

fn max_files() -> usize {
    util::env_num("SYNTARA_MAX_FILES", 20000)
}

fn max_file_bytes() -> usize {
    util::env_num("SYNTARA_MAX_FILE_BYTES", 1_048_576)
}

fn mtime_secs(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One parsed line of the repository root `.gitignore`.
#[derive(Clone, Debug)]
struct IgnoreRule {
    pattern: String,
    negated: bool,
    dir_only: bool,
    anchored: bool,
}

fn parse_gitignore(root: &Path) -> Vec<IgnoreRule> {
    let Ok(text) = fs::read_to_string(root.join(".gitignore")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, line) = match line.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let dir_only = line.ends_with('/');
        let stripped = line.trim_end_matches('/');
        let pattern = stripped.strip_prefix('/').unwrap_or(stripped);
        if pattern.is_empty() {
            continue;
        }
        out.push(IgnoreRule {
            pattern: pattern.to_string(),
            negated,
            dir_only,
            anchored: pattern.contains('/'),
        });
    }
    out
}

/// Minimal gitignore glob: `*` stays within a path component, `**` crosses
/// components, `?` matches one non-slash character.
fn glob_match(pattern: &str, text: &str) -> bool {
    fn m(p: &[char], t: &[char]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            '*' => {
                let mut pi = 1;
                while pi < p.len() && p[pi] == '*' {
                    pi += 1;
                }
                let rest = &p[pi..];
                if pi > 1 {
                    for i in 0..=t.len() {
                        if m(rest, &t[i..]) {
                            return true;
                        }
                    }
                    false
                } else {
                    let mut i = 0;
                    loop {
                        if m(rest, &t[i..]) {
                            return true;
                        }
                        if i >= t.len() || t[i] == '/' {
                            return false;
                        }
                        i += 1;
                    }
                }
            }
            '?' => !t.is_empty() && t[0] != '/' && m(&p[1..], &t[1..]),
            c => !t.is_empty() && t[0] == c && m(&p[1..], &t[1..]),
        }
    }
    let pc: Vec<char> = pattern.chars().collect();
    let tc: Vec<char> = text.chars().collect();
    m(&pc, &tc)
}

fn rule_matches(rule: &IgnoreRule, rel: &str, is_dir: bool) -> bool {
    if rule.dir_only && !is_dir {
        // A directory-only pattern also excludes files inside a matching dir;
        // the walker prunes directories first, this covers the direct call.
        if rule.anchored {
            return false;
        }
    }
    let rel = rel.trim_start_matches("./");
    if rule.anchored {
        // Match the full relative path or any ancestor directory path.
        let comps: Vec<&str> = rel.split('/').collect();
        for take in (1..=comps.len()).rev() {
            let prefix = comps[..take].join("/");
            let target_is_dir = take < comps.len() || is_dir;
            if rule.dir_only && !target_is_dir {
                continue;
            }
            if glob_match(&rule.pattern, &prefix) {
                return true;
            }
        }
        false
    } else {
        // Non-anchored patterns match any path component (file or dir name).
        let parts: Vec<&str> = rel.split('/').collect();
        for (i, part) in parts.iter().enumerate() {
            let part_is_dir = i + 1 < parts.len() || is_dir;
            if rule.dir_only && !part_is_dir {
                continue;
            }
            if glob_match(&rule.pattern, part) {
                return true;
            }
        }
        false
    }
}

/// Last matching rule wins, honoring `!` negation in order.
fn is_gitignored(rules: &[IgnoreRule], rel: &str, is_dir: bool) -> bool {
    let mut ignored = false;
    for rule in rules {
        if rule_matches(rule, rel, is_dir) {
            ignored = !rule.negated;
        }
    }
    ignored
}

fn walk(root: &Path, rules: &[IgnoreRule]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| name.clone());
            if meta.is_dir() {
                if symbols::is_ignored_dir(&name) || is_gitignored(rules, &rel, true) {
                    continue;
                }
                stack.push(path);
            } else if meta.is_file() {
                if symbols::language_for(&name).is_some()
                    && meta.len() <= max_file_bytes() as u64
                    && !is_gitignored(rules, &rel, false)
                {
                    out.push(path);
                }
            }
            if out.len() >= max_files() {
                return out;
            }
        }
    }
    out
}

/// Build an index, or refresh incrementally against `previous` (reusing
/// symbols of unchanged files by path + mtime + size).
fn build_with(root: &Path, previous: Option<&Index>) -> Result<Index> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let rules = parse_gitignore(&root);
    let mut cache: BTreeMap<String, (i64, u64, Vec<Symbol>)> = BTreeMap::new();
    if let Some(prev) = previous {
        for f in &prev.files {
            cache.insert(f.path.clone(), (f.mtime, f.size, f.symbols.clone()));
        }
    }
    let mut files = Vec::new();
    for path in walk(&root, &rules) {
        let rel = path
            .strip_prefix(&root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"));
        let Some(lang) = symbols::language_for(&path.to_string_lossy()) else {
            continue;
        };
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let mtime = mtime_secs(&meta);
        let size = meta.len();
        let syms = match cache.get(&rel) {
            Some((m, s, syms)) if *m == mtime && *s == size && !syms.is_empty() => syms.clone(),
            _ => {
                let Ok(content) = fs::read_to_string(&path) else {
                    continue;
                };
                symbols::extract(&content, lang)
            }
        };
        if syms.is_empty() {
            continue;
        }
        files.push(FileEntry {
            path: rel,
            language: lang.to_string(),
            symbols: syms,
            mtime,
            size,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Index {
        root: root.to_string_lossy().replace('\\', "/"),
        generated_at: util::unix_now(),
        files,
    })
}

#[allow(dead_code)]
pub fn build(root: &Path) -> Result<Index> {
    build_with(root, None)
}

pub fn load(root: &Path) -> Option<Index> {
    let path = index_path(root);
    let value = util::read_json(&path)?;
    serde_json::from_value(value).ok()
}

pub fn save(index: &Index) -> Result<()> {
    let path = index_path(Path::new(&index.root));
    let mut value = serde_json::to_value(index)?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert("version".to_string(), json!(2));
        obj.insert("tool".to_string(), json!("syntara"));
    }
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    util::atomic_write(&path, &bytes)
}

pub fn ensure(root: &Path, force: bool) -> Result<Index> {
    let previous = load(root);
    if let Some(existing) = &previous {
        let stale_secs = util::env_num("SYNTARA_STALE_SECS", 600);
        if !force && util::unix_now() - existing.generated_at < stale_secs as i64 {
            return Ok(existing.clone());
        }
    }
    let index = build_with(root, previous.as_ref())?;
    save(&index)?;
    Ok(index)
}

fn name_regex(name: &str) -> Regex {
    Regex::new(&format!(r"\b{}\b", regex::escape(name))).unwrap()
}

pub fn iter_symbols<'a>(index: &'a Index) -> impl Iterator<Item = (&'a FileEntry, &'a Symbol)> {
    index
        .files
        .iter()
        .flat_map(|f| f.symbols.iter().map(move |s| (f, s)))
}

pub fn find<'a>(index: &'a Index, query: &str, kind: Option<&str>, limit: usize) -> Vec<(&'a FileEntry, &'a Symbol)> {
    let needle = query.to_ascii_lowercase();
    iter_symbols(index)
        .filter(|(_, s)| {
            s.name.to_ascii_lowercase().contains(&needle)
                && kind.map(|k| s.kind == k).unwrap_or(true)
        })
        .take(limit)
        .collect()
}

pub fn exact<'a>(index: &'a Index, name: &str) -> Vec<(&'a FileEntry, &'a Symbol)> {
    let mut hits: Vec<_> = iter_symbols(index)
        .filter(|(_, s)| s.name == name)
        .collect();
    if hits.is_empty() {
        let lower = name.to_ascii_lowercase();
        hits = iter_symbols(index)
            .filter(|(_, s)| s.name.to_ascii_lowercase() == lower)
            .collect();
    }
    hits
}

pub struct Ref {
    pub path: String,
    pub line: u32,
    pub text: String,
    pub defining: bool,
}

pub fn references(index: &Index, name: &str, limit: usize) -> Result<Vec<Ref>> {
    let re = name_regex(name);
    let root = Path::new(&index.root);
    let def_lines: std::collections::HashSet<(String, u32)> = exact(index, name)
        .into_iter()
        .map(|(f, s)| (f.path.clone(), s.line))
        .collect();
    let mut out = Vec::new();
    for file in &index.files {
        if out.len() >= limit {
            break;
        }
        let full = root.join(&file.path);
        let Ok(content) = fs::read_to_string(&full) else {
            continue;
        };
        for (i, raw) in content.lines().enumerate() {
            if !re.is_match(raw) {
                continue;
            }
            let line_no = (i + 1) as u32;
            let defining = def_lines.contains(&(file.path.clone(), line_no));
            if defining && raw.trim_start().len() <= raw.trim_start().len() + 0 {
                // Definitions are still listed, but flagged; callers decide.
            }
            out.push(Ref {
                path: file.path.clone(),
                line: line_no,
                text: raw.trim().chars().take(180).collect(),
                defining,
            });
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}

pub fn overview(index: &Index) -> Vec<(String, BTreeMap<String, usize>, usize)> {
    let mut dirs: BTreeMap<String, (BTreeMap<String, usize>, usize)> = BTreeMap::new();
    for file in &index.files {
        let dir = file.path.split('/').next().unwrap_or("(root)").to_string();
        if file.path.contains('/') {
            let entry = dirs.entry(dir).or_insert_with(|| (BTreeMap::new(), 0));
            entry.1 += 1;
            for s in &file.symbols {
                *entry.0.entry(s.kind.clone()).or_insert(0) += 1;
            }
        } else {
            let entry = dirs.entry("(root files)".to_string()).or_insert_with(|| (BTreeMap::new(), 0));
            entry.1 += 1;
            for s in &file.symbols {
                *entry.0.entry(s.kind.clone()).or_insert(0) += 1;
            }
        }
    }
    dirs.into_iter()
        .map(|(dir, (kinds, files))| (dir, kinds, files))
        .collect()
}

pub fn stats(index: &Index) -> serde_json::Value {
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut langs: BTreeMap<String, usize> = BTreeMap::new();
    let mut symbol_total = 0usize;
    for file in &index.files {
        *langs.entry(file.language.clone()).or_insert(0) += 1;
        for s in &file.symbols {
            *kinds.entry(s.kind.clone()).or_insert(0) += 1;
            symbol_total += 1;
        }
    }
    json!({
        "root": index.root,
        "generated_at": index.generated_at,
        "age_seconds": util::unix_now() - index.generated_at,
        "files_indexed": index.files.len(),
        "symbols": symbol_total,
        "by_kind": kinds,
        "by_language": langs,
    })
}

pub fn search(index: &Index, query: &str, limit: usize) -> Result<Vec<(String, u32, String)>> {
    let re = Regex::new(&regex::escape(query)).context("invalid search pattern")?;
    let root = Path::new(&index.root);
    let mut out = Vec::new();
    for file in &index.files {
        if out.len() >= limit {
            break;
        }
        let Ok(content) = fs::read_to_string(root.join(&file.path)) else {
            continue;
        };
        for (i, raw) in content.lines().enumerate() {
            if re.is_match(raw) {
                out.push((
                    file.path.clone(),
                    (i + 1) as u32,
                    raw.trim().chars().take(180).collect(),
                ));
                if out.len() >= limit {
                    break;
                }
            }
        }
    }
    Ok(out)
}

pub fn doctor_value() -> serde_json::Value {
    let root = repo_root();
    let state = util::state_dir();
    let writable = util::ensure_dir(&state).is_ok();
    let loaded = load(&root);
    let (indexed, generated) = match &loaded {
        Some(i) => (i.files.len(), Some(i.generated_at)),
        None => (0, None),
    };
    json!({
        "state_directory": state.display().to_string(),
        "state_writable": writable,
        "repo_root": root.display().to_string(),
        "index_path": index_path(&root).display().to_string(),
        "index_present": loaded.is_some(),
        "files_indexed": indexed,
        "generated_at": generated,
        "index_fresh": loaded
            .map(|i| util::unix_now() - i.generated_at < util::env_num("SYNTARA_STALE_SECS", 600) as i64)
            .unwrap_or(false),
        "languages": ["python","rust","go","typescript","javascript","java","csharp","c-family","ruby","kotlin","swift","php"],
    })
}
