# Flowline

Futures order-flow and options analytics for Databento. Flowline builds 15-second candles, a 7-day rolling volume profile, footprint imbalances, TPO / Market Profile, sweeps, absorption, options flow, and GEX.

It runs immediately on a built-in ES/NQ sample tape. A Databento API key is optional.

## Workspace

- `flow-core` — analytics library
- `flow-server` — `flowline` CLI, HTTP API, WebSocket feed, and web UI

Agent context for the architecture, Databento conventions, formulas, API, and tests is in [`AGENTS.md`](AGENTS.md). Research notes and formulas are in [`docs/RESEARCH.md`](docs/RESEARCH.md). `CLAUDE.md` and `GEMINI.md` point at those files.

## Run locally

```bash
cargo run -p flow-server -- serve --port 8080
```

Open [http://127.0.0.1:8080](http://127.0.0.1:8080).

The default listener is `127.0.0.1`. Browser API requests must be same-origin. To allow remote clients on a trusted network, set `FLOWLINE_ALLOW_REMOTE=1` and bind an explicit interface with `--host`. The API has no authentication. Any allowed client can change modes, clear cache entries and initiate billable data requests.

Without `DATABENTO_API_KEY`, the server loads the built-in sample and labels it as sample data. Switch the UI between **Historical** replay and **Live** simulated ticks.

The same UI is also in `public/`, with precomputed ES and NQ sample snapshots. A static host can serve that folder when the Rust server is not available. In that mode the page labels itself as a published sample view and simulates live ticks in the browser. Static charts support multiples of 15 seconds. Databento history, local DBN replay, and the live API still require `flowline serve`.

### Databento

```bash
export DATABENTO_API_KEY=db-...
cargo run -p flow-server -- serve --port 8080
```

When the key is set, `flowline serve` still binds immediately and then downloads recent `GLBX.MDP3` data (`ES.FUT`, `NQ.FUT`, `ES.OPT`, `NQ.OPT`) for the selected lookback (`1H` / `6H` / `1D` / `3D` / `7D`, default `1H`) in the background. The UI shows chunk progress and refreshes when the snapshot is ready. Live mode opens a Databento Live session. Weekend requests snap back to Friday's Globex close so the window is not empty. Initial history failure switches to isolated sample data and reports the cause. A failed refresh or range change keeps the existing view. Select the range or timeframe again to retry. DBN replay never adds synthetic ticks. Use one execution stream per contract and time interval. Overlapping DBN trade files produce an error.

### Disk cache

Flowline stores compressed entries under `flowline-v3/` in the cache directory. Each entry covers one schema and exact UTC interval. Clearing the cache removes verified entries in that namespace. Earlier cache versions are ignored. Cache is enabled by default.

```bash
cargo run -p flow-server -- serve --port 8080 --cache
cargo run -p flow-server -- serve --port 8080 --no-cache
cargo run -p flow-server -- serve --port 8080 --cache-dir ~/.cache/flowline --cache-ttl-secs 300
```

`FLOWLINE_CACHE=0|1`, `FLOWLINE_CACHE_DIR`, and `FLOWLINE_CACHE_TTL_SECS` override the same settings. Completed past trading days stay cached; today's partial chunk expires after the TTL. The UI has a **Cache: On/Off** toggle and a **Refresh / Bypass Cache** button.

Force the sample even when a key is present:

```bash
cargo run -p flow-server -- serve --sample
```

### Local DBN files

```bash
cargo run -p flow-server -- serve --dbn path/to/file.dbn.zst --dbn path/to/defs.dbn
```

Both `.dbn` and `.dbn.zst` are accepted. Supported records include `trades`, `tbbo`, `mbp-1`, `mbp-10`, `mbo`, `definition`, and `statistics` (open interest).

## CLI

```bash
# Historical snapshot summary
cargo run -p flow-server -- historical --symbol ES --sample

# Simulated live ticks
cargo run -p flow-server -- live --symbol ES --sample --limit 30

# Databento historical window (RFC3339, UTC)
cargo run -p flow-server -- historical --symbol ES --dataset GLBX.MDP3 \
  --start 2026-12-18T14:30:00Z --end 2026-12-18T16:30:00Z
```

## API

- `GET /api/health`
- `GET /api/status`
- `GET /api/snapshot?symbol=ES&candles=8000&range=1d` returns a saved load error for a failed range and native interval. Add `retry=true` once to retry, then omit it while polling. WebSocket updates and ordinary polls do not restart failed loads.
- `GET /api/history?symbol=ES&range=7d` (`refresh=true` or `cache=false` bypasses disk cache)
- `GET /api/orderflow?symbol=NQ&depth=10&trades=100` returns the front-month order book (best bids and asks first) and recent trades (newest first). `depth` is limited to 1–50 and `trades` to 0–200.
- `GET /api/cache` and `POST /api/cache` with `{"enabled":true}` or `{"clear":true}`
- `POST /api/mode` with `{"mode":"historical"}` or `{"mode":"live"}`
- `GET /api/ws` sends snapshots and sequenced updates. A subscription such as `{"symbol":"ES","range":"6h","bar_secs":"15"}` selects the native interval. Load it through HTTP first. Mode is shared across clients.

Apply each delta once in sequence within its generation. Replace matching candle buckets and append event arrays, trimming to the supplied lengths. Replace changed zone and analytics sections, including explicit nulls. Resubscribe on a sequence gap. A changed contract, generation, or burst exceeding the retained delta tail triggers a fresh snapshot.

Live refresh replays a journal of up to 250,000 events from the exclusive history boundary. A coverage gap aborts the refresh. Switching to Historical clears the journal. Older trades than the last accepted trade for a contract are ignored across all analytics. Equal timestamps preserve feed order.

## Tests

```bash
RUSTFLAGS="-D warnings" cargo test --locked
node crates/flow-server/tests/ui.cjs
```

## Analytics defaults

| Surface | Default |
| --- | --- |
| Candles | 15 seconds, with buy/sell volume, delta, and CVD |
| Volume profile | Trailing 7 days, tick bins, POC, 70% VAH/VAL |
| Footprint | Diagonal imbalance at 300%, minimum volume 6 |
| TPO | 30-minute RTH brackets, Initial Balance from A+B, marked partial or unavailable if incomplete |
| Session | New York trading date, print-weighted RTH VWAP, previous RTH and overnight levels |
| Confluence | Latest 80 retrospective matches against current levels |
| Options | Up to 50,000 prints per parent root |
| Sweeps | Same `ts_event` / `F_LAST` group, or a 5 ms burst, at least 3 levels |
| GEX | Black-76 on `GLBX.MDP3`; dealers long calls and short puts |

The dealer-positioning sign is an assumption. Open interest does not identify who holds the contract. See the research notes for Black-76, Black-Scholes, Lee-Ready, and the value-area expansion.
