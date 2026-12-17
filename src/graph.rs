//! Deterministic repository graph: file-to-file dependency edges recovered
//! from import statements plus symbol-reference heuristics. This is the
//! Rust, offline reimplementation of Understand-Anything's knowledge-graph
//! idea - no LLM, no network, reproducible output.

use crate::index::Index;
use regex::Regex;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub weight: usize,
    pub kind: String,
}

#[derive(Clone, Debug)]
pub struct Graph {
    pub root: String,
    pub nodes: Vec<(String, String, usize)>, // path, language, symbol_count
    pub edges: Vec<Edge>,
}

fn files_set(index: &Index) -> BTreeSet<String> {
    index.files.iter().map(|f| f.path.clone()).collect()
}

fn join_rel(dir: &str, spec: &str) -> String {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for seg in spec.split('/') {
        match seg {
            "." | "" => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn try_match(files: &BTreeSet<String>, candidates: &[String]) -> Option<String> {
    for c in candidates {
        if files.contains(c) {
            return Some(c.clone());
        }
    }
    // Suffix match: any indexed file whose path ends with the candidate
    // (handles src/ roots and workspace layouts).
    for c in candidates {
        let suffix = format!("/{}", c);
        if let Some(hit) = files.iter().find(|f| f.ends_with(&suffix)) {
            return Some(hit.clone());
        }
        if files.contains(c) {
            return Some(c.clone());
        }
    }
    None
}

fn ts_candidates(dir: &str, spec: &str) -> Vec<String> {
    let base = join_rel(dir, spec);
    let mut out = Vec::new();
    for ext in ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"] {
        out.push(format!("{}.{}", base, ext));
    }
    for ext in ["ts", "tsx", "js", "jsx", "mjs", "cjs"] {
        out.push(format!("{}/index.{}", base, ext));
    }
    out
}

fn py_candidates(current: &str, module: &str, level: usize) -> Vec<String> {
    let dir = match current.rfind('/') {
        Some(pos) => current[..pos].to_string(),
        None => String::new(),
    };
    let mut base = dir;
    for _ in 1..level.max(1) {
        if let Some(pos) = base.rfind('/') {
            base = base[..pos].to_string();
        }
    }
    let module_rel = module.replace('.', "/");
    let target = if module.is_empty() {
        base.clone()
    } else if base.is_empty() {
        module_rel.clone()
    } else {
        format!("{}/{}", base, module_rel)
    };
    vec![
        format!("{}.py", target),
        format!("{}/__init__.py", target),
        module_rel.clone(),
        format!("{}.py", module_rel),
        format!("{}/__init__.py", module_rel),
    ]
}

fn rust_candidates(current: &str, path: &str, is_mod_decl: bool) -> Vec<String> {
    let dir = match current.rfind('/') {
        Some(pos) => current[..pos].to_string(),
        None => String::new(),
    };
    let segments: Vec<String> = path
        .split("::")
        .filter(|s| !s.is_empty() && *s != "self" && *s != "super" && *s != "crate")
        .map(str::to_string)
        .collect();
    let mut out = Vec::new();
    if is_mod_decl {
        let joined = segments.join("/");
        if !joined.is_empty() {
            out.push(format!("{}/{}.rs", dir, joined));
            out.push(format!("{}/{}/mod.rs", dir, joined));
            out.push(format!("{}.rs", joined));
            out.push(format!("{}/mod.rs", joined));
        }
        return out;
    }
    // `use crate::a::b` or bare `use a::b`: try src-root style and suffix.
    let joined = segments.join("/");
    if !joined.is_empty() {
        out.push(format!("src/{}.rs", joined));
        out.push(format!("src/{}/mod.rs", joined));
        out.push(format!("{}.rs", joined));
        out.push(format!("{}/mod.rs", joined));
        out.push(format!("{}/{}.rs", dir, joined));
        out.push(format!("{}/{}/mod.rs", dir, joined));
    }
    // Keep only the last two segments for suffix matching inside try_match.
    if segments.len() >= 2 {
        let tail = segments[segments.len() - 2..].join("/");
        out.push(format!("{}.rs", tail));
        out.push(format!("{}/mod.rs", tail));
    }
    out
}

fn dir_match(files: &BTreeSet<String>, dir_name: &str) -> Option<String> {
    let suffix = format!("/{}/", dir_name);
    files
        .iter()
        .filter(|f| f.contains(&suffix))
        .min_by_key(|f| f.len())
        .cloned()
}

fn import_edges(index: &Index, files: &BTreeSet<String>) -> Vec<Edge> {
    let r = regexes();

    let mut raw: BTreeMap<(String, String), (usize, String)> = BTreeMap::new();
    for file in &index.files {
        let dir = match file.path.rfind('/') {
            Some(pos) => file.path[..pos].to_string(),
            None => String::new(),
        };
        let Ok(content) = std::fs::read_to_string(std::path::Path::new(&index.root).join(&file.path))
        else {
            continue;
        };
        for (i, line) in content.lines().enumerate() {
            if i > 200 {
                break;
            }
            let mut resolved: Option<String> = None;
            match file.language.as_str() {
                "rust" => {
                    if let Some(c) = r.use_re.captures(line) {
                        let path = c[1].to_string();
                        resolved = try_match(files, &rust_candidates(&file.path, &path, false));
                    }
                    if resolved.is_none() {
                        if let Some(c) = r.mod_re.captures(line) {
                            resolved = try_match(
                                files,
                                &rust_candidates(&file.path, &c[1].to_string(), true),
                            );
                        }
                    }
                }
                "python" => {
                    if let Some(c) = r.py_from.captures(line) {
                        let dots = c[1].len();
                        let module = c[2].to_string();
                        resolved =
                            try_match(files, &py_candidates(&file.path, &module, dots));
                    }
                    if resolved.is_none() {
                        if let Some(c) = r.py_import.captures(line) {
                            resolved = try_match(files, &py_candidates(&file.path, &c[1].to_string(), 1));
                        }
                    }
                }
                "typescript" | "javascript" => {
                    for re in [&r.ts_from, &r.ts_side, &r.require] {
                        if let Some(c) = re.captures(line) {
                            let spec = c[1].to_string();
                            if spec.starts_with('.') || spec.starts_with('/') {
                                resolved = try_match(files, &ts_candidates(&dir, &spec));
                            }
                            if resolved.is_some() {
                                break;
                            }
                        }
                    }
                }
                "go" => {
                    if let Some(c) = r.go_import.captures(line) {
                        let segs: Vec<&str> =
                            c[1].split('/').filter(|s| !s.is_empty()).collect();
                        if segs.len() >= 2 {
                            if let Some(hit) = dir_match(files, segs[segs.len() - 1]) {
                                resolved = Some(hit);
                            }
                        }
                    }
                }
                "java" | "csharp" => {
                    if let Some(c) = r.jvm_import.captures(line) {
                        let class_path = c[1].replace('.', "/");
                        let ext = if file.language == "java" {
                            "java"
                        } else {
                            "cs"
                        };
                        resolved = try_match(
                            files,
                            &[format!("{}.{}", class_path, ext),
                              format!("src/{}.{}", class_path, ext)],
                        );
                    }
                }
                _ => {}
            }
            let to = match resolved {
                Some(t) => t,
                None => continue,
            };
            if to == file.path {
                continue;
            }
            let key = (file.path.clone(), to);
            let entry = raw.entry(key).or_insert((0, "import".to_string()));
            entry.0 += 1;
        }
    }
    raw.into_iter()
        .map(|((from, to), (weight, kind))| Edge { from, to, weight, kind })
        .collect()
}

fn ref_edges(index: &Index, _files: &BTreeSet<String>, max_edges: usize) -> Vec<Edge> {
    // Map each symbol name to its first defining file.
    let mut name_map: HashMap<String, String> = HashMap::new();
    for file in &index.files {
        for s in &file.symbols {
            if s.name.chars().count() < 3 {
                continue;
            }
            name_map.entry(s.name.clone()).or_insert_with(|| file.path.clone());
        }
    }
    let word_re = &regexes().word;
    let mut raw: BTreeMap<(String, String), usize> = BTreeMap::new();
    for file in &index.files {
        let Ok(content) = std::fs::read_to_string(std::path::Path::new(&index.root).join(&file.path))
        else {
            continue;
        };
        for m in word_re.find_iter(&content) {
            let token = m.as_str();
            if let Some(def_file) = name_map.get(token) {
                if *def_file != file.path {
                    *raw.entry((file.path.clone(), def_file.clone())).or_insert(0) += 1;
                }
            }
        }
    }
    let mut edges: Vec<Edge> = raw
        .into_iter()
        .map(|((from, to), weight)| Edge {
            from,
            to,
            weight,
            kind: "symbol-ref".to_string(),
        })
        .collect();
    edges.sort_by(|a, b| b.weight.cmp(&a.weight).then(a.from.cmp(&b.from)));
    edges.truncate(max_edges);
    edges
}

struct Regexes {
    use_re: Regex,
    mod_re: Regex,
    py_import: Regex,
    py_from: Regex,
    ts_from: Regex,
    ts_side: Regex,
    require: Regex,
    go_import: Regex,
    jvm_import: Regex,
    word: Regex,
}

fn regexes() -> &'static Regexes {
    static CACHE: OnceLock<Regexes> = OnceLock::new();
    CACHE.get_or_init(|| Regexes {
        use_re: Regex::new(r"^\s*use\s+([A-Za-z_][A-Za-z0-9_:]*)").unwrap(),
        mod_re: Regex::new(r"^\s*(?:pub\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;").unwrap(),
        py_import: Regex::new(r"^\s*import\s+([A-Za-z_][\w\.]*)").unwrap(),
        py_from: Regex::new(r"^\s*from\s+(\.*)([\w\.]*)\s+import\b").unwrap(),
        ts_from: Regex::new(r#"^\s*(?:import|export)[^'"\n]*from\s*['"]([^'"]+)['"]"#).unwrap(),
        ts_side: Regex::new(r#"^\s*import\s*['"]([^'"]+)['"]"#).unwrap(),
        require: Regex::new(r#"\brequire\s*\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap(),
        go_import: Regex::new(r#"^\s*(?:_\s+)?"([a-zA-Z0-9_\-\.\/]+)"\s*$"#).unwrap(),
        jvm_import: Regex::new(r"^\s*import\s+(?:static\s+)?([A-Za-z_][\w\.]*)\s*;").unwrap(),
        word: Regex::new(r"\b[A-Za-z_][A-Za-z0-9_]{2,}\b").unwrap(),
    })
}

pub fn build(index: &Index, include_refs: bool, max_edges: usize) -> Graph {
    let files = files_set(index);
    let mut edges = import_edges(index, &files);
    if include_refs {
        edges.extend(ref_edges(index, &files, max_edges));
    }
    // Merge duplicate (from,to) pairs keeping the heaviest weight and the
    // import kind when present.
    let mut merged: BTreeMap<(String, String), Edge> = BTreeMap::new();
    for e in edges {
        let key = (e.from.clone(), e.to.clone());
        match merged.get_mut(&key) {
            Some(existing) => {
                existing.weight += e.weight;
                if existing.kind != "import" {
                    existing.kind = e.kind.clone();
                }
            }
            None => {
                merged.insert(key, e);
            }
        }
    }
    let mut edges: Vec<Edge> = merged.into_values().collect();
    edges.sort_by(|a, b| b.weight.cmp(&a.weight).then(a.from.cmp(&b.from)));
    edges.truncate(max_edges);
    let nodes = index
        .files
        .iter()
        .map(|f| (f.path.clone(), f.language.clone(), f.symbols.len()))
        .collect();
    Graph {
        root: index.root.clone(),
        nodes,
        edges,
    }
}

impl Graph {
    pub fn in_degree(&self) -> HashMap<&str, usize> {
        let mut map: HashMap<&str, usize> = HashMap::new();
        for e in &self.edges {
            *map.entry(e.to.as_str()).or_insert(0) += e.weight;
        }
        map
    }

    pub fn out_degree(&self) -> HashMap<&str, usize> {
        let mut map: HashMap<&str, usize> = HashMap::new();
        for e in &self.edges {
            *map.entry(e.from.as_str()).or_insert(0) += e.weight;
        }
        map
    }

    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "root": self.root,
            "nodes": self.nodes.iter().map(|(p, l, s)| json!({
                "path": p, "language": l, "symbols": s
            })).collect::<Vec<_>>(),
            "edges": self.edges.iter().map(|e| json!({
                "from": e.from, "to": e.to, "weight": e.weight, "kind": e.kind
            })).collect::<Vec<_>>(),
        })
    }

    pub fn text_summary(&self) -> String {
        let indeg = self.in_degree();
        let mut hubs: Vec<(String, usize)> =
            indeg.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        hubs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut text = String::new();
        text.push_str(&format!(
            "graph: {} nodes, {} edges\n",
            self.nodes.len(),
            self.edges.len()
        ));
        text.push_str("top depended-upon files:\n");
        for (path, weight) in hubs.iter().take(5) {
            text.push_str(&format!("  {} <- {} incoming\n", path, weight));
        }
        let connected: BTreeSet<&str> = self
            .edges
            .iter()
            .flat_map(|e| [e.from.as_str(), e.to.as_str()])
            .collect();
        let orphans: Vec<&String> = self
            .nodes
            .iter()
            .map(|(p, _, _)| p)
            .filter(|p| !connected.contains(p.as_str()))
            .collect();
        text.push_str(&format!("orphan files (no edges): {}\n", orphans.len()));
        for p in orphans.iter().take(5) {
            text.push_str(&format!("  {}\n", p));
        }
        text
    }
}

fn normalize_file(graph: &Graph, needle: &str) -> Option<String> {
    let needle = needle.trim().trim_start_matches("./").replace('\\', "/");
    if needle.is_empty() {
        return None;
    }
    if graph.nodes.iter().any(|(p, _, _)| p == &needle) {
        return Some(needle);
    }
    let suffix = format!("/{}", needle);
    if let Some((p, _, _)) = graph.nodes.iter().find(|(p, _, _)| p.ends_with(&suffix)) {
        return Some(p.clone());
    }
    // basename fallback when unique
    let mut matches: Vec<String> = graph
        .nodes
        .iter()
        .filter(|(p, _, _)| p.rsplit('/').next().unwrap_or(p) == needle)
        .map(|(p, _, _)| p.clone())
        .collect();
    matches.sort();
    matches.dedup();
    if matches.len() == 1 { matches.pop() } else { None }
}

pub fn impact(graph: &Graph, file: &str, depth: usize) -> serde_json::Value {
    let Some(target) = normalize_file(graph, file) else {
        return json!({"file": file, "found": false, "error": "file not found in graph nodes"});
    };
    let mut reverse: BTreeMap<String, Vec<(String, usize, String)>> = BTreeMap::new();
    for e in &graph.edges {
        reverse.entry(e.to.clone()).or_default().push((e.from.clone(), e.weight, e.kind.clone()));
    }
    let mut direct: Vec<serde_json::Value> = reverse
        .get(&target)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|(from, weight, kind)| json!({"file": from, "weight": weight, "kind": kind}))
        .collect();
    direct.sort_by(|a,b| b["weight"].as_u64().cmp(&a["weight"].as_u64()).then(a["file"].as_str().cmp(&b["file"].as_str())));

    // transitive reverse closure
    let mut seen: BTreeSet<String> = BTreeSet::new();
    seen.insert(target.clone());
    let mut frontier: Vec<String> = direct.iter().filter_map(|d| d["file"].as_str().map(|s| s.to_string())).collect();
    let mut layers: Vec<serde_json::Value> = Vec::new();
    for d in 0..depth.max(1) {
        let mut next: Vec<String> = Vec::new();
        let mut layer: Vec<String> = Vec::new();
        for f in &frontier {
            if !seen.insert(f.clone()) { continue; }
            layer.push(f.clone());
            if let Some(preds) = reverse.get(f) {
                for (p, _, _) in preds {
                    if !seen.contains(p) { next.push(p.clone()); }
                }
            }
        }
        layer.sort();
        layer.dedup();
        if !layer.is_empty() {
            layers.push(json!({"depth": d + 1, "files": layer}));
        }
        frontier = next;
        frontier.sort(); frontier.dedup();
        if frontier.is_empty() { break; }
    }
    let transitive: Vec<String> = seen.into_iter().filter(|p| p != &target).collect();
    json!({
        "file": target,
        "found": true,
        "direct_dependents": direct,
        "direct_count": direct.len(),
        "transitive_dependents": transitive,
        "transitive_count": transitive.len(),
        "layers": layers,
    })
}

pub fn hotspots(graph: &Graph, limit: usize) -> serde_json::Value {
    let indeg = graph.in_degree();
    let outdeg = graph.out_degree();
    let mut rows: Vec<(String, usize, usize, usize)> = graph
        .nodes
        .iter()
        .map(|(p, _, syms)| {
            let i = *indeg.get(p.as_str()).unwrap_or(&0);
            let o = *outdeg.get(p.as_str()).unwrap_or(&0);
            (p.clone(), i, o, *syms)
        })
        .collect();
    let mut by_in = rows.clone();
    by_in.sort_by(|a,b| b.1.cmp(&a.1).then((b.1+b.2).cmp(&(a.1+a.2))).then(a.0.cmp(&b.0)));
    let mut by_out = rows.clone();
    by_out.sort_by(|a,b| b.2.cmp(&a.2).then((b.1+b.2).cmp(&(a.1+a.2))).then(a.0.cmp(&b.0)));
    rows.sort_by(|a,b| (b.1+b.2).cmp(&(a.1+a.2)).then(b.1.cmp(&a.1)).then(a.0.cmp(&b.0)));
    let pack = |v: &Vec<(String,usize,usize,usize)>| -> Vec<serde_json::Value> {
        v.iter().take(limit).map(|(p,i,o,s)| json!({"file":p,"incoming":i,"outgoing":o,"symbols":s,"total":i+o})).collect()
    };
    json!({
        "root": graph.root,
        "nodes": graph.nodes.len(),
        "edges": graph.edges.len(),
        "top_connected": pack(&rows),
        "top_dependents": pack(&by_in),
        "top_spreaders": pack(&by_out),
    })
}

pub fn understand(index: &Index, graph: &Graph) -> serde_json::Value {
    let indeg = graph.in_degree();
    let outdeg = graph.out_degree();
    let mut hubs: Vec<(String, usize)> = indeg.iter().map(|(k, v)| (k.to_string(), *v)).collect();
    hubs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut spreaders: Vec<(String, usize)> = outdeg.iter().map(|(k, v)| (k.to_string(), *v)).collect();
    spreaders.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let connected: BTreeSet<&str> = graph
        .edges
        .iter()
        .flat_map(|e| [e.from.as_str(), e.to.as_str()])
        .collect();
    let orphans: Vec<String> = graph
        .nodes
        .iter()
        .map(|(p, _, _)| p.clone())
        .filter(|p| !connected.contains(p.as_str()))
        .collect();
    let mut entry_files: Vec<String> = Vec::new();
    for file in &index.files {
        let name = file.path.rsplit('/').next().unwrap_or(&file.path);
        if matches!(
            name,
            "main.py" | "__main__.py" | "main.rs" | "lib.rs" | "mod.rs" | "main.go" | "index.ts"
                | "index.tsx" | "index.js" | "Main.java" | "Program.cs"
        ) || (file.language == "rust" && file.symbols.iter().any(|s| s.name == "main"))
            || (file.language == "go" && file.symbols.iter().any(|s| s.name == "main"))
            || (file.language == "python"
                && file
                    .symbols
                    .iter()
                    .any(|s| s.name == "main" || s.name == "__main__"))
        {
            entry_files.push(file.path.clone());
        }
    }
    let mut biggest: Vec<(String, usize)> = index
        .files
        .iter()
        .map(|f| (f.path.clone(), f.symbols.len()))
        .collect();
    biggest.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    json!({
        "root": index.root,
        "entry_points": entry_files.into_iter().take(10).collect::<Vec<_>>(),
        "hub_files": hubs.into_iter().take(10).map(|(p, w)| json!({"file": p, "incoming": w})).collect::<Vec<_>>(),
        "spreaders": spreaders.into_iter().take(10).map(|(p, w)| json!({"file": p, "outgoing": w})).collect::<Vec<_>>(),
        "orphans": orphans.iter().take(20).collect::<Vec<_>>(),
        "orphan_count": orphans.len(),
        "biggest_files": biggest.into_iter().take(10).map(|(p, s)| json!({"file": p, "symbols": s})).collect::<Vec<_>>(),
        "edges": graph.edges.len(),
        "nodes": graph.nodes.len(),
    })
}
