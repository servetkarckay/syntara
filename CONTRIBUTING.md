# Contributing

Thanks for improving Syntara.

## Proposing changes

- Open an issue before larger work.
- Keep one concern per pull request.
- New behavior needs a test that would fail without it.

## Development setup

```bash
cargo build --release --offline
cargo test --offline
./tests/smoke.sh
```

## Coding style

- Idiomatic Rust, no new dependencies without a stated reason.
- Never print secrets; fail open in hook paths.

## Commit conventions

Short imperative subject, then a body explaining why.

## Pull requests

- Describe the motivation and the behavior change.
- Paste `cargo test` and `./tests/smoke.sh` output.

## Issues

Use the issue templates for bug reports and feature requests.
