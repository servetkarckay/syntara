# Syntara

Terminal-based semantic code navigation for OpenCode: index, symbols, references, LSP, rename/edit, call graph, understanding, visualization, impact and hotspots - CLI and MCP server. An independent Rust reimplementation of the Serena idea - no source code was copied (see `NOTICE`).

## Features

- Index a project and query symbols, definitions and references across files.
- LSP integration for diagnostics and semantic queries (`lsp`), with status reporting.
- Safe edits: `rename`, `replace`, `insert-after` (dry-run first).
- Call graph, `understand`, `visualize`, `impact` and `hotspots` for architecture questions.
- MCP tools: `syntara_find_symbol`, `syntara_definition`, `syntara_references`,
  `syntara_overview`, `syntara_graph`, `syntara_impact`, `syntara_hotspots`,
  `syntara_rename`, `syntara_replace_symbol`, `syntara_insert_after`,
  `syntara_lsp_status` (plus a server-info tool).

## CLI

```bash
syntara init
syntara index <path>
syntara symbols <path>            # list symbols
syntara symbol <name>
syntara refs <name>
syntara overview [--json]
syntara search <query>
syntara lsp [status]
syntara graph <name>
syntara understand <path>
syntara visualize <path>
syntara impact <name>
syntara hotspots <path>
syntara definition <name>
syntara rename <old> <new> [--dry-run]
syntara replace <old> <new> [--dry-run]
syntara insert-after <anchor> <text>
syntara mcp
syntara install
syntara doctor
syntara version
```

## MCP tools

| Tool | Purpose |
|---|---|
| `syntara_find_symbol` | Find symbols by name. |
| `syntara_definition` | Go to a symbol definition. |
| `syntara_references` | Find references. |
| `syntara_overview` | Project structure overview. |
| `syntara_graph` | Call graph for a symbol. |
| `syntara_impact` | What a change affects. |
| `syntara_hotspots` | Most-referenced / changing code. |
| `syntara_rename` | Rename a symbol safely. |
| `syntara_replace_symbol` | Replace a symbol definition. |
| `syntara_insert_after` | Insert code after an anchor. |
| `syntara_lsp_status` | LSP availability/status. |

## Install

```bash
cd /root/syntara
./install.sh
```

Installs the binary to `~/.config/opencode/bin/syntara` and registers the
OpenCode integration. State lives under ``~/.syntara`` by default.

## Development

```bash
cargo test --offline
cargo build --release --offline
./tests/smoke.sh
```

## License

MIT. See `LICENSE` and `NOTICE`.
