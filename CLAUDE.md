# Claude Code

Read [`AGENTS.md`](AGENTS.md) before editing this repository. It is the source of truth for architecture, Databento conventions, analytics formulas, API behavior, and test commands. Design citations live in [`docs/RESEARCH.md`](docs/RESEARCH.md). If those notes and `AGENTS.md` differ, follow `AGENTS.md` and the tests.

## Quick start

Flowline is a Rust workspace for futures order-flow and options analytics. `flow-core` is the analytics library. `flow-server` builds the `flowline` CLI, HTTP API, WebSocket feed, and web UI. The app runs on a built-in ES/NQ sample tape when `DATABENTO_API_KEY` is unset.

```bash
RUSTFLAGS="-D warnings" cargo test
cargo run -p flow-server -- serve --host 127.0.0.1 --port 8080 --sample
```

Open `http://127.0.0.1:8080`. Keep sample mode working without an API key. Do not commit keys, `.env`, or `.dbn` files.
