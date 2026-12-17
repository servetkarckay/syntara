#!/usr/bin/env bash
# Smoke tests for Syntara using an isolated state directory and fixture repo.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${SYNTARA_BIN:-$REPO/target/release/syntara}"
[ -x "$BIN" ] || { echo "binary not built: $BIN" >&2; exit 1; }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export SYNTARA_HOME="$TMP/home"
WORK="$TMP/repo"
mkdir -p "$WORK/src"

fail() { echo "FAIL: $*" >&2; exit 1; }

cat > "$WORK/src/store.py" <<'PY'
class Repo:
    def load(self, key):
        return key

def save_state(state):
    return state

def main():
    save_state(Repo().load("key"))
PY
cat > "$WORK/src/store.rs" <<'RS'
pub struct Store {
    pub name: String,
}

impl Store {
    pub fn new() -> Self {
        Self { name: String::new() }
    }

    pub fn load(&self, key: &str) -> &str {
        key
    }
}
RS
cat > "$WORK/src/handler.go" <<'GO'
package main

type Server struct {
    Name string
}

func (s *Server) Start() error {
    return nil
}

func NewServer() *Server {
    return &Server{}
}
GO
cat > "$WORK/src/app.ts" <<'TS'
export class App {
  start(): void {}
}

export function bootstrap(config: string): App {
  return new App();
}

export interface Options {
  debug: boolean;
}
TS

# 1. Index and per-language extraction.
"$BIN" init >/dev/null
"$BIN" index --repo "$WORK" > "$TMP/index.txt"
grep -q "4 files" "$TMP/index.txt" || fail "index file count wrong: $(cat "$TMP/index.txt")"
grep -q "symbols from" "$TMP/index.txt" || fail "index output malformed"

"$BIN" symbols load --repo "$WORK" > "$TMP/symbols.txt"
grep -q "src/store.py:2 method load (in Repo)" "$TMP/symbols.txt" || fail "python method extraction failed"
grep -q "method load (in Store)" "$TMP/symbols.txt" || fail "rust method extraction failed"

"$BIN" symbol Store --repo "$WORK" > "$TMP/symbol.txt"
grep -q "src/store.rs:1 struct Store" "$TMP/symbol.txt" || fail "rust struct lookup failed"
grep -q "src/store.rs:5 impl Store" "$TMP/symbol.txt" || fail "rust impl lookup failed"

"$BIN" refs load --repo "$WORK" > "$TMP/refs.txt"
grep -q "definition" "$TMP/refs.txt" || fail "reference extraction missing definitions"
grep -q "save_state(Repo().load" "$TMP/refs.txt" || fail "call site reference missing"

"$BIN" symbol Server --repo "$WORK" | grep -q "struct Server" || fail "go struct extraction failed"
"$BIN" symbols --repo "$WORK" --kind interface | grep -q "src/app.ts" || fail "ts interface extraction failed"
"$BIN" symbols --repo "$WORK" | grep -q "method Start (in Server)" || fail "go method parent failed"

# 1b. Incremental index metadata, compact save, and .gitignore walk.
mkdir -p "$WORK/generated"
cat > "$WORK/generated/skip.rs" <<'RSX'
pub fn skip_generated_symbol() {}
RSX
printf 'generated/\n' > "$WORK/.gitignore"
"$BIN" index --force --repo "$WORK" >/dev/null
python3 - "$TMP/home/repos" <<'PYIDX'
import glob, json, os, sys
files = glob.glob(os.path.join(sys.argv[1], "*.json"))
assert len(files) == 1, files
raw = open(files[0]).read()
assert len(raw.splitlines()) == 1, "index json should be compact single line"
d = json.loads(raw)
assert d.get("version") == 2
assert len(d["files"]) == 4, d["files"]
for f in d["files"]:
    assert f["mtime"] > 0, f
    assert f["size"] > 0, f
    assert not f["path"].startswith("generated/"), f
print("incremental index ok")
PYIDX
if "$BIN" symbols skip_generated_symbol --repo "$WORK" | grep -q "skip_generated_symbol"; then
  fail ".gitignore directory was indexed"
fi

# 2. Stats, overview, doctor, JSON outputs.
"$BIN" stats --json --repo "$WORK" | grep -q '"files_indexed": 4' || fail "stats json wrong"
"$BIN" overview --json --repo "$WORK" | grep -q '"directory"' || fail "overview json wrong"
"$BIN" doctor --json | grep -q '"state_writable": true' || fail "doctor failed"
"$BIN" symbol Store --json --repo "$WORK" | grep -q '"count": 2' || fail "symbol json wrong"
"$BIN" search bootstrap --repo "$WORK" | grep -q "src/app.ts" || fail "text search failed"

# 3. MCP stdio protocol.
python3 - "$BIN" "$WORK" <<'PY'
import json, subprocess, sys, os
binary, work = sys.argv[1], sys.argv[2]
msgs = [
    {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
    {"jsonrpc": "2.0", "method": "notifications/initialized"},
    {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
    {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
     "params": {"name": "syntara_find_symbol", "arguments": {"query": "load"}}},
    {"jsonrpc": "2.0", "id": 4, "method": "tools/call",
     "params": {"name": "syntara_references", "arguments": {"name": "save_state"}}},
    {"jsonrpc": "2.0", "id": 5, "method": "tools/call",
     "params": {"name": "syntara_overview", "arguments": {}}},
]
env = dict(os.environ, SYNTARA_REPO=work)
proc = subprocess.run([binary, "mcp"], input="\n".join(json.dumps(m) for m in msgs),
                      capture_output=True, text=True, env=env)
assert proc.returncode == 0, proc.stderr
by_id = {}
for line in proc.stdout.splitlines():
    if not line.strip():
        continue
    msg = json.loads(line)
    if msg.get("id") is not None:
        by_id[msg["id"]] = msg
init = by_id[1]["result"]
assert init["serverInfo"]["name"] == "syntara", init
assert init["protocolVersion"] == "2024-11-05", init
tools = [t["name"] for t in by_id[2]["result"]["tools"]]
assert "syntara_find_symbol" in tools and "syntara_references" in tools, tools
find_text = by_id[3]["result"]["content"][0]["text"]
assert "src/store.py:2 method load (in Repo)" in find_text, find_text
refs_text = by_id[4]["result"]["content"][0]["text"]
assert "definition" in refs_text and "save_state(Repo().load" in refs_text, refs_text
overview_text = by_id[5]["result"]["content"][0]["text"]
assert "files" in overview_text and "symbols" in overview_text, overview_text
print("mcp protocol ok")
PY

# 4. Editing primitives: rename (preview + apply), replace body, insert after.
cp "$WORK/src/store.py" "$TMP/rename-src.py"
"$BIN" index --repo "$WORK" --force >/dev/null
"$BIN" rename load renamed --repo "$WORK" > "$TMP/rename-preview.txt"
grep -q "preview" "$TMP/rename-preview.txt" || fail "rename preview missing"
cmp "$WORK/src/store.py" "$TMP/rename-src.py" || fail "rename preview modified files"
"$BIN" rename load renamed --apply --repo "$WORK" > "$TMP/rename-apply.txt"
grep -q "renamed" "$TMP/rename-apply.txt" || fail "rename apply failed"
grep -q "def renamed(self" "$WORK/src/store.py" || fail "rename did not edit python method"
grep -q "pub fn renamed" "$WORK/src/store.rs" || fail "rename did not edit rust method"
"$BIN" rename missing name --repo "$WORK" >/dev/null 2>&1 && fail "rename of unknown symbol accepted" || true
"$BIN" rename "bad name" ok --repo "$WORK" >/dev/null 2>&1 && fail "non-identifier rename accepted" || true
"$BIN" rename bootstrap App --repo "$WORK" >/dev/null 2>&1 && fail "rename collision accepted" || true
"$BIN" rename bootstrap launch --repo "$WORK" > "$TMP/rename-diff.txt"
grep -q " - " "$TMP/rename-diff.txt" || fail "rename diff old line missing"
grep -q " + " "$TMP/rename-diff.txt" || fail "rename diff new line missing"
grep -q "launch" "$TMP/rename-diff.txt" || fail "rename diff replacement missing"

# Replace the python body of `save_state` keeping its signature.
"$BIN" index --repo "$WORK" --force >/dev/null
"$BIN" replace save_state --body '    return [state]' --apply --repo "$WORK" >/dev/null
grep -q "def save_state(state):" "$WORK/src/store.py" || fail "replace kept signature failed"
grep -q "return \[state\]" "$WORK/src/store.py" || fail "replace body missing"
"$BIN" index --repo "$WORK" --force >/dev/null
"$BIN" insert-after save_state --text '' --apply --repo "$WORK" >/dev/null || true
"$BIN" replace save_state --body '' --apply --repo "$WORK" >/dev/null || true

# One-liner rust body replacement.
cat > "$WORK/src/oneline.rs" <<'RS2'
pub fn answer() -> i32 { 40 }
RS2
"$BIN" index --repo "$WORK" --force >/dev/null
"$BIN" replace answer --body '41' --apply --repo "$WORK" >/dev/null
grep -qE "pub fn answer\(\) -> i32 \{[^}]*41[^}]*\}" "$WORK/src/oneline.rs" || fail "one-liner replace failed"

# 5. Language server integration (conditional).
if command -v rust-analyzer >/dev/null 2>&1; then
  "$BIN" lsp | grep -q "rust: rust-analyzer (available)" || fail "lsp status wrong"
  export PATH="$HOME/.cargo/bin:$PATH"
  if "$BIN" symbols extract --lsp --repo "$REPO" --json 2>/dev/null | grep -q '"source": "lsp"'; then
    :
  else
    fail "lsp workspace symbols failed"
  fi
else
  "$BIN" lsp | grep -q "heuristics" || fail "lsp fallback note missing"
fi

# 6. Graph, understand and visualize.
python3 - "$WORK" <<'PY2'
from pathlib import Path
work = Path(__import__("sys").argv[1])
# Cross-file imports so the graph has real edges in every language family.
(work / "src" / "app.ts").write_text(
    (work / "src" / "app.ts").read_text()
    + "\nimport { bootstrap } from './store';\nimport type { Options } from './store';\n"
)
(work / "src" / "store.py").write_text(
    (work / "src" / "store.py").read_text()
    + "\nfrom store import Repo\nimport store\n"
)
PY2
"$BIN" graph --repo "$WORK" > "$TMP/graph.txt"
grep -qE "graph: [0-9]+ nodes, [0-9]+ edges" "$TMP/graph.txt" || fail "graph summary malformed: $(head -1 "$TMP/graph.txt")"
grep -q "incoming" "$TMP/graph.txt" || fail "graph edges missing"
"$BIN" graph --json --repo "$WORK" | grep -q '"edges"' || fail "graph json missing"
"$BIN" graph --imports-only --repo "$WORK" | grep -qE "graph: [0-9]+ nodes" || fail "imports-only graph failed"
"$BIN" understand --json --repo "$WORK" | grep -q '"entry_points"' || fail "understand json missing"
"$BIN" understand --repo "$WORK" | grep -q "entry points:" || fail "understand text missing"
"$BIN" visualize --repo "$WORK" --output "$TMP/map.html" >/dev/null
grep -q "Syntara repository map" "$TMP/map.html" || fail "map html missing title"
grep -q "Content-Security-Policy" "$TMP/map.html" || fail "map html missing CSP"
if grep -qE "src=[^>]*https?:|fetch\(|XMLHttpRequest" "$TMP/map.html"; then
  fail "map html references network resources"
fi

# 6b. Impact / hotspots (graph-derived).
"$BIN" hotspots --limit 5 --json --repo "$TMP" > "$TMP/hotspots.json"
python3 - "$TMP/hotspots.json" <<'PY2'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["nodes"] >= 2
assert len(d["top_connected"]) >= 1
print("hotspots ok")
PY2

"$BIN" impact src/store.py --depth 2 --json --repo "$WORK" > "$TMP/impact.json"
python3 - "$TMP/impact.json" <<'PY2'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["found"] is True
assert "direct_dependents" in d
assert "transitive_dependents" in d
print("impact ok")
PY2

# 7. Fail-open behaviors: malformed MCP input and unknown tool.
printf '%s\n' 'not json' '{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"nope","arguments":{}}}' \
  | "$BIN" mcp > "$TMP/mcp2.txt"
grep -q '"code":-32700' "$TMP/mcp2.txt" || fail "parse error response missing"
grep -q 'unknown tool' "$TMP/mcp2.txt" || fail "unknown tool handling missing"

# 7b. MCP compact/limited output and byte cap.
SYNTARA_REPO="$WORK" "$BIN" mcp > "$TMP/mcp-graph.txt" <<'EOF'
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"syntara_graph","arguments":{"limit":1}}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"syntara_stats","arguments":{}}}
EOF
python3 - "$TMP/mcp-graph.txt" <<'PYMCP'
import json, sys
lines = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
assert len(lines) == 2
graph_text = lines[0]["result"]["content"][0]["text"]
assert "\n" not in graph_text.strip(), "graph JSON should be compact"
g = json.loads(graph_text)
assert len(g["edges"]) <= 1, g["edges"]
stats_text = lines[1]["result"]["content"][0]["text"]
assert "\n" not in stats_text.strip(), "stats JSON should be compact"
assert json.loads(stats_text)["files_indexed"] >= 4
print("mcp compact ok")
PYMCP
SYNTARA_REPO="$WORK" SYNTARA_MCP_MAX_BYTES=80 "$BIN" mcp > "$TMP/mcp-cap.txt" <<'EOF'
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"syntara_find_symbol","arguments":{"query":"","limit":100}}}
EOF
grep -q "truncated" "$TMP/mcp-cap.txt" || fail "MCP plain-text byte cap not applied"

# 7c. Rust-native opencode.json install merge (no Node).
OC="$TMP/oc-merge"
mkdir -p "$OC"
cat > "$OC/opencode.json" <<'JSON'
{"plugins":["keep-me"],"skills":{"paths":["/keep"]},"mcp":{"other":{"type":"local","command":["x"]}}}
JSON
chmod 640 "$OC/opencode.json"
"$BIN" install --config-dir "$OC" --bin "$BIN" > "$TMP/install.txt"
grep -q "registered mcp.syntara" "$TMP/install.txt" || fail "install output missing"
"$BIN" install --config-dir "$OC" --bin "$BIN" >/dev/null
python3 - "$OC/opencode.json" "$BIN" <<'PYOC'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["plugins"] == ["keep-me"]
assert d["skills"] == {"paths": ["/keep"]}
assert d["mcp"]["other"] == {"type": "local", "command": ["x"]}
assert d["mcp"]["syntara"] == {"type": "local", "command": [sys.argv[2], "mcp"]}
print("install merge ok")
PYOC
[ "$(stat -c %a "$OC/opencode.json")" = "640" ] || fail "install did not preserve existing config mode"
OC2="$TMP/oc-new"
"$BIN" install --config-dir "$OC2" --bin "$BIN" >/dev/null
[ "$(stat -c %a "$OC2/opencode.json")" = "600" ] || fail "new opencode.json not written 0600"

# 8. ASCII-only CLI output sanity.
if LC_ALL=C grep -nP '[^\x00-\x7F]' "$TMP/index.txt" "$TMP/symbols.txt" "$TMP/refs.txt" "$TMP/symbol.txt"; then
  fail "non-ASCII CLI output"
fi

echo "smoke tests passed"
