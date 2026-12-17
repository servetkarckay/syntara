# Architecture

## Architecture summary

- Modules: 9 across 1 language group(s)
- Layer `src`: 9 module(s) [Rust]
- Import edges: external=20, local=14, std=28
- HTTP routes: 0 (0 verified, 0 inferred)
- Layers are derived from directory structure and imports; nothing is assumed that the code does not show.

> Status: `inferred` (medium) - id `architecture-summary`
> Sources: `src/edit.rs`, `src/graph.rs`, `src/index.rs`, `src/lsp.rs`, `src/main.rs`, `src/mcp.rs`, `src/symbols.rs`, `src/util.rs`, `src/visualize.rs`

```mermaid
flowchart LR
  src["src (9 files)"]
  tests["tests (1 files)"]
```
