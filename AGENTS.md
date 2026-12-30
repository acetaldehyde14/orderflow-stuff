# Flowline agent guide

Read this file before changing code. Design notes and source citations are in [`docs/RESEARCH.md`](docs/RESEARCH.md). When this file and the research notes disagree, the implementation described here is what the code does.

## Purpose

Flowline is a Rust futures order-flow and options analytics engine for Databento. It builds 15-second candles by default, cumulative volume delta, a rolling volume profile, footprint imbalances, TPO / Market Profile, big trades, sweeps, absorption, options flow, and gamma exposure. The UI opens on **NQ** in **Live** mode.

It runs with no API key. The built-in sample tape covers ES and NQ regular trading hours. With `DATABENTO_API_KEY` set, the server can pull Databento historical data and open a live session. Local `.dbn` and `.dbn.zst` files can be replayed instead.

The product name in the UI and CLI is Flowline. The repository may be named `orderflow-stuff`.

## Workspace map

```
Cargo.toml                 workspace: flow-core, flow-server
Cargo.lock                 pinned dependency graph; databento 0.65.1, dbn 0.74.0
README.md                  human run instructions
AGENTS.md                  this file
CLAUDE.md                  Claude Code entry; points here
GEMINI.md                  Gemini CLI entry; points here
docs/RESEARCH.md           Databento SDK, DBN conventions, microstructure formulas
crates/flow-core/          analytics library, no Databento dependency
crates/flow-server/        flowline binary, Databento I/O, HTTP, WebSocket, UI
crates/flow-server/static/ UI served when public/ is absent
public/                    same UI plus precomputed sample snapshots for static hosts
```

### `flow-core`

| File | Owns |
| --- | --- |
| `src/lib.rs` | `PRICE_SCALE` (`1_000_000_000`), `UNDEF_PRICE`, `F_LAST` (`1 << 7`), price conversion, `flags_is_last` |
| `src/types.rs` | `Side`, `Action`, `Instrument`, `Trade`, `Quote`, `BookUpdate`, `MarketEvent`, tick helpers |
| `src/order_flow.rs` | Bounded 200-trade tape per future and order-book depth for the DOM panel |
| `src/engine.rs` | `AnalyticsEngine`, `EngineConfig`, `Snapshot`. Feed events with `on_event` / `on_events`, read with `snapshot(root, candle_limit)` |
| `src/candles.rs` | 15-second OHLCV, buy/sell volume, delta, CVD, min/max delta, embedded footprint |
| `src/profile.rs` | Shared POC and value-area expansion |
| `src/volume_profile.rs` | Rolling volume profile by UTC day |
| `src/footprint.rs` | Bid/ask imprint, compact `[price, bid, ask]` rows, diagonal imbalances, stacks, unfinished auctions, high-volume nodes, per-bar POC/VA |
| `src/tpo.rs` | RTH TPO letters, Initial Balance, TPO POC and value area |
| `src/book.rs` | Resting book from MBO order updates and MBP level snapshots |
| `src/sweeps.rs` | Multi-level sweep grouping |
| `src/big_trades.rs` | Same-event aggregation and size thresholds |
| `src/absorption.rs` | Book-reload absorption, TBBO rejection proxy, and sweep-linked absorption zones |
| `src/options_flow.rs` | Option print classification, premium, block and sweep flags |
| `src/greeks.rs` | Black-76, Black-Scholes, IV solver, gamma, vega |
| `src/gex.rs` | Strike GEX, walls, zero-gamma, dealer sign convention |
| `src/sample.rs` | Deterministic ES/NQ sample tape and `live_tick` |
| `tests/pipeline.rs` | Historical replay equals incremental replay |

Library entry points: `flow_core::AnalyticsEngine`, `flow_core::sample::generate_sample`, `flow_core::sample::live_tick`.

### `flow-server`

| File | Owns |
| --- | --- |
| `src/main.rs` | CLI: `serve`, `historical`, `live`, cache flags |
| `src/ingest.rs` | Sample load, DBN file decode, streaming Historical `get_range`, Live subscribe/start/next_record |
| `src/dbn_map.rs` | Maps DBN records into `MarketEvent` |
| `src/cache.rs` | zstd disk cache for Databento definition and day chunks |
| `src/loader.rs` | In-flight `(symbol, range)` coalescing and lookback LRU |
| `src/server.rs` | Non-blocking bind, background bootstrap, live loop, HTTP routes, WebSocket, static files |
| `static/index.html`, `static/styles.css`, `static/app.js`, `static/imprint.js` | Dark trading UI and Volume Imprint renderer |
| `tests/cli_sample.rs` | `flowline historical --symbol ES --sample` prints an ESZ6 summary |

Binary name: `flowline`.

### Frontend

`public/` is a copy of the UI plus `sample-es.json` and `sample-nq.json`. The server looks for static files in this order: `public/`, `crates/flow-server/static/`, `static/`, then the crate `static/` directory. If you change the UI, update both `crates/flow-server/static/` and `public/`, including `imprint.js`. The JSON snapshots are API responses from the sample tape; regenerate them from a running server if snapshot shape changes:

```bash
curl -sS 'http://127.0.0.1:8080/api/snapshot?symbol=ES&candles=45000&range=7d' -o public/sample-es.json
curl -sS 'http://127.0.0.1:8080/api/snapshot?symbol=NQ&candles=45000&range=7d' -o public/sample-nq.json
```

The browser calls `/api/health` first. If that fails, it loads the sample JSON and simulates live ticks locally. That path is for static hosting. Databento, DBN replay, and the real analytics loop require `flowline serve`.

The main candle chart (15-second by default, with a TF selector for 30s / 1m / 5m / 15m / custom) draws optional layers: footprint delta, sweep-absorption bubbles and zones, options-flow markers, labelled GEX horizontals, big-trade bubbles, and POC/VAH/VAL plus TPO IB/POC references. Toolbar toggles are Footprint, Sweeps / Absorption, Options Flow, GEX Lines, Big Trades, 7D Vol Profile, and TPO. A Volume Imprint group selects Off, Bid/Ask, Ladder, Profile, Delta, or Volume, plus tick interval, O/C Bar, and an Imprint Settings popover (naked POC, value area, imbalances, stacked S/R, absorption, summary profile, totals). A lookback selector next to Historical / Live chooses `6H`, `1D`, `3D`, `7D`, or a compact Custom value such as `12h`. Hover tooltips read the same snapshot fields in historical and live mode. The UI requests enough candles for the selected range (up to 45,000) so a 7-day window stays on screen. The chart opens on the latest ~80 bars and can zoom out or pan across the full loaded window. Volume Imprint opens on about 18 bars so the numbers stay readable. Reset returns to that tighter default. Auto-Y uses about 7% padding around the visible candle highs and lows; key GEX walls expand the scale only when they sit just outside that range, and farther strikes pin as edge markers.

The Chart+ menu selects candle, OHLC, line, or Heikin Ashi charts and enables SMA 20, EMA 50, session VWAP with deviation bands, and a volume/delta pane. VWAP resets at 18:00 America/New_York. The same menu provides horizontal lines, trend lines, rectangles, Fibonacci retracements, and a measurement tool, with undo, plus the DOM / Time & Sales panel. The Workspace menu saves and loads named layouts and manages alerts. `chart-lib.js` contains pure chart calculations and `chart-features.js` implements these controls; keep both copies in sync.

The top header can collapse with the `−` (`Collapse header`) control. Collapsed mode hides the multi-row header, shows a ~28px strip with symbol, last price, live status dot, and `+` (`Expand header`), persists in `localStorage` as `flowline.headerCollapsed`, and immediately grows the chart canvas by the reclaimed height. Chart navigation is client-side and survives the 350 ms live redraw. Wheel or pinch zooms horizontally around the cursor from the full loaded window down to about 12 bars. Default wheel zoom matches TradingView: wheel up zooms in, wheel down zooms out. `Invert Scroll` flips wheel and trackpad direction. Dragging the plot uses TradingView grab-hand panning: drag right to reveal older bars, drag left to reveal newer bars, drag down to raise the price window, and drag up to lower it. A vertical drag disengages Y auto-fit so Call Walls, the gamma flip, and Put Walls can be inspected off-screen. `Shift`+wheel or `Alt`+wheel scrolls price; a two-finger trackpad pan uses `deltaX` / `deltaY`. `↑` / `↓` nudge price, and `Auto Y` restores the automatic scale. `Scroll Lock` disables wheel zoom, wheel pan, and canvas drag-pan so the page can scroll, while crosshair hover and the toolbar buttons stay active. The lock stays on across live ticks and symbol switches. Dragging the right price-axis gutter stretches or compresses Y; double-clicking that gutter, `Auto Y`, or Reset restores auto-fit to the visible candles plus nearby key GEX levels. A dashed crosshair shows a price pill, a New York time pill, and an OHLCV + delta readout. `+` / `−` / Reset sit in the chart header; Follow appears after the viewport leaves the right edge. Double-clicking the plot resets zoom and pan. If `autoFollow` is on, new candles advance the window; if the user panned into history, the viewport stays anchored by candle `start_ns`. Canvas drawing slices to the visible bar index range so 10,000–40,000 loaded bars stay responsive.

The chart has a bottom timescale in America/New_York. Tick density follows zoom: `HH:MM:SS` when tightly zoomed, `HH:MM` at session scale, and a bold date label on day boundaries. Labels include an `ET` / `EST` / `EDT` zone tag. Subtle vertical gridlines align to those ticks. Displayed times in tooltips, tapes, and the crosshair use `America/New_York`; wire timestamps stay UTC epoch nanoseconds.

Key GEX walls and the gamma flip expand the price scale when they sit near spot; otherwise they pin as labelled `↑`/`↓` edge markers. Every GEX line spans the full plot width in every zoom and pan state. `GexProfile.levels` includes `call_wall`, `put_wall`, `gamma_flip`, and every remaining strike with non-zero net GEX. Secondary strikes use dashed teal (positive) or rose (negative) lines with labels such as `GEX · 6375 · +$42.5M`. Labels skip collisions with each other and with Y-axis ticks.

## Data model and Databento conventions

Internal prices stay in DBN fixed point until a snapshot is rendered.

| Item | Rule |
| --- | --- |
| Price | `i64`, decimal = `raw / 1e9`. `PRICE_SCALE = 1_000_000_000`. Unset price is `UNDEF_PRICE = i64::MAX`. |
| Time | `ts_event` and `ts_recv` are UNIX nanoseconds. Candles bucket on `ts_event`. |
| Trade `side` | Aggressor. `'B'` buy, `'A'` sell, `'N'` none. |
| `action` | `'A'` add, `'C'` cancel, `'M'` modify, `'R'` clear, `'T'` trade, `'F'` fill. |
| `flags` | Bit field. Test `F_LAST` with AND (`flags_is_last` / `Trade::is_last`). Never compare the whole flags byte to 128. |
| `F_LAST` | Bit `1 << 7` (128). Last record of one venue event for an instrument. |

Supported schemas and how `dbn_map.rs` maps them:

| Schema | Mapping |
| --- | --- |
| `trades` | `MarketEvent::Trade` with no quote |
| `tbbo` / `mbp-1` | TBBO emits `MarketEvent::Trade` when `action == 'T'` (aggressor + BBO). MBP-1 depth records emit quotes only and skip trades so the same print is not counted twice. TBBO carries the BBO from before the trade. A futures quote (and a trade that carries BBO size) updates top-of-book `fut.book` depth when the book has no L2 levels, so live absorption can use L1 size. Quotes do not replace a multi-level MBP-10 book. |
| `mbp-10` | Book updates only. Trade records (`action == 'T'`) are skipped; trades come from TBBO. Rust levels are `msg.levels`, an array, not `bid_px_00` fields. |
| `mbo` | Trade if `action == 'T'`, otherwise a `BookUpdate` with `order_id`. |
| `definition` | `Instrument`: symbol, class `F`/`C`/`P`, strike, expiration, underlying, multiplier, tick. |
| `statistics` | Open interest only when `stat_type == 9` and quantity is not `i64::MAX`. |

`ohlcv-1s` is not ingested. Trade-side analytics need prints.

In `dbn` 0.74, `action`, `side`, and `stat_type` are raw fields, not methods. `BidAskPair` is not `Copy`. `DynDecoder::from_file(path, VersionUpgradePolicy::default())` reads both `.dbn` and `.dbn.zst`.

Datasets:

- `GLBX.MDP3`: CME futures and futures options. Default pricing model is Black-76. The server's Databento historical bundle and live session use this dataset.
- `OPRA.PILLAR`: equity and index options. `greeks::model_for_dataset` returns Black-Scholes for this dataset name. The running server does not open an OPRA session. To price OPRA, set `EngineConfig::pricing_model` to `PricingModel::BlackScholes` and feed mapped events into `AnalyticsEngine`.

### Ingestion modes

`flowline serve` binds the HTTP/WebSocket port immediately, then loads history in the background. `/api/health`, `/api/status`, `/api/snapshot`, and `/api/ws` respond while `loading` is true. Concurrent requests for the same `(symbol, range)` join one in-flight fetch.

Source selection after bind, in order:

1. `--dbn` files, if any were passed. Source `dbn`.
2. Else, if `--sample` is absent and `DATABENTO_API_KEY` is non-empty, fetch recent `GLBX.MDP3` history for the active symbol first. Source `databento` or `cache`. On empty results or error, fall back to the sample.
3. Else the built-in sample. Source `sample`.

While a load is running, `source` is `loading`. Status and snapshot envelopes include `loading`, `progress_stage`, `chunks_completed`, `chunks_total`, `cache_hit`, `cache_enabled`, and `error`.

Historical Databento window used by `serve`: snap `end` to the latest active CME Globex session (if `end` falls in the Friday 17:00–Sunday 18:00 America/New_York weekend closure, rewind `end` to Friday 17:00 New York), then set `start = end - lookback`. Before fetching, `client.metadata().get_dataset_range(dataset)` supplies the dataset end and per-schema ends; the request end is clamped to the earliest of those, and `start` shifts back by the same amount so the lookback duration is preserved. The dataset range is reused for 45 seconds. If a schema request still returns `data_end_after_available_end`, the available-end timestamp is parsed from the error and that request is retried once. Default lookback is 1 hour; the UI also offers `6H`, `1D`, `3D`, and `7D`. CLI `--days` / `--hours` and the UI range selector can request up to 7 days. Symbols are `ES.FUT`, `NQ.FUT`, `ES.OPT`, and `NQ.OPT`, parent symbology. Futures schemas: definition, tbbo, mbp-10, statistics. Options schemas: definition, tbbo, statistics. An options fetch error is logged and skipped. Definition requests start at UTC midnight of the window start date, or the previous Friday if that date is Saturday or Sunday, because Databento publishes the full definition snapshot at UTC midnight Monday through Friday. Trade, book, and statistics requests are fetched in hour-sized chunks and ingested immediately; raw chunk buffers are dropped after aggregation. Hour chunks keep a day of MBP-10 from being decoded into one oversized buffer. Expanding the UI range re-fetches Databento only when the requested lookback is longer than the range already loaded. At most two lookback engines stay in RAM; older ranges reload from the disk cache.

Live mode without a usable Databento session emits `sample::live_tick` every 350 ms. Clicking Live starts a Databento Live client whenever `DATABENTO_API_KEY` is set and the server was not launched with `--sample` or `--dbn`, even while history is still loading, after history was loaded from cache (`source` `cache`), or when the process started in historical mode. After history loads, the live session reconnects and replays from the historical coverage end so trades between that end and the first live connection are included. Later reconnects replay from the earliest per-instrument watermark. Records already covered by history are dropped. Definitions never advance that watermark. The watermark skips overlap only during reconnect replay, separately for each instrument and record type, so trades that share a timestamp still apply. Switching back to Live resets the watermark. The live loop connects one `LiveClient` to `GLBX.MDP3` and subscribes `ES.FUT`, `NQ.FUT`, `ES.OPT`, and `NQ.OPT` with parent symbology (`stype_in=parent`) for tbbo, mbp-10, definition, and statistics. If Databento returns an authorization error that mentions `mbp-10` (for example `Not authorized for mbp-10 schema`), the live session downgrades depth to `mbp-1` for the rest of the server run and reconnects with tbbo, mbp-1, definition, and statistics. `FLOWLINE_LIVE_DEPTH=mbp-1` starts live on mbp-1. Historical schemas stay on mbp-10. `LiveFeed::next_event` surfaces Databento `ErrorMsg` / `ErrorMsgV1` text in `live_error` instead of dropping the record. System heartbeats and subscription acks are logged and skipped. After a live read error or unexpected close, reconnect waits with exponential backoff (2s, 4s, 8s, capped at 15s), except the one-time mbp-10 → mbp-1 fallback, which reconnects immediately. Backoff resets once live records are flowing. Parent symbology is the Live default used by the Databento Rust example; continuous symbols such as `ES.c.0` are unnecessary because the engine already selects the liquid front month. Incoming records update the open candle, CVD, footprint, and last price, roll into a new 15-second candle on bucket change, and trigger incremental WebSocket deltas. Live feed status is exposed as `live_feed` (`connecting`, `streaming`, `simulated`, `error`), `live_error`, and `last_live_age_ms`. Connect, subscribe, and read errors stay visible in the note (`LIVE · connecting...`, `LIVE · streaming (last tick 0.4s ago)`, or the Databento error text).

Switching the UI back to Historical rebuilds the engine from the tape loaded at startup. Live ticks applied after startup are discarded.

Definitions must be seen before trades for that `instrument_id`. Trades for unknown instruments are dropped. The snapshot for a root uses the outright future with the most traded volume, then the nearest expiration. Calendar spreads are ignored for that choice.

Sample tape: sessions 2026-12-10, 11, 14, 15, 16, 17, 18, RTH 09:30–16:15 America/New_York. Instruments `ESZ6` (id 1001, tick 0.25, multiplier 50) and `NQZ6` (id 1002, tick 0.25, multiplier 20). The last session plants a sweep, an absorption, and a big trade. ES and NQ options definitions are re-emitted each day because spot drifts. The generator is deterministic.

## Analytics implemented

Defaults live in `EngineConfig::default()`.

### Futures aggressor

If the trade `side` is buy or sell, that side is used. Otherwise, at or above the ask is buy, at or below the bid is sell, else the tick test against the previous classified price. Unchanged or missing previous price stays unclassified.

### 15-second candles and CVD

Flowline does **not** ingest Databento `ohlcv-1s` or exchange 15-second bars. Native candles are built from trade prints. Default `CANDLE_NS = 15_000_000_000`. Bucket start is `ts_event / bar_ns * bar_ns` (UTC epoch alignment). `EngineConfig.bar_secs` (default 15) selects the native bucket. Multiples of the native interval (`30s`, `1m`, `5m`, `15m`, custom `45s` / `2m`) re-aggregate OHLCV, delta, CVD, and footprint bid/ask cells from the stored native bars without re-fetching Databento. Sub-15s or non-multiple custom sizes (`5s`, `20s`) rebuild the engine from trades at that `bar_secs`.

Each candle stores open, high, low, close, volume, buy volume, sell volume, `delta = buy_volume - sell_volume`, trade count, running CVD, `min_delta` / `max_delta` reached while the bar was open, and a footprint. The footprint serializes compact `rows` of `[price, bid_volume, ask_volume]` plus per-bar `poc` / `vah` / `val`. Snapshot `schema_version` is 3. Buy aggressor adds size to buy volume and CVD. Sell aggressor adds size to sell volume and subtracts from CVD. Unclassified prints add to volume and trade count only. The open candle is included in snapshots. At most `candle_capacity` (45,000) finished candles are kept. The HTTP snapshot returns the latest `candles` query value, clamped to 20..=45,000. When `candles` is omitted, the limit follows the lookback range: 2,000 for 6H, 8,000 for 1D, 24,000 for 3D, and 45,000 for 7D, and grows for finer `bar_secs`. Custom lookbacks such as `12h`, `36h`, or `2d` are accepted on `range` or `lookback_hours` and clamped to 1..=168 hours.

### Volume profile

Window default is 7 UTC days: `day = ts_event / 86_400_000_000_000`, keeping days `>= latest_day - (window_days - 1)`. Bins are tick indexes. Buy and sell volume are stored separately. Unclassified size is split: buy gets `size / 2`, sell gets the remainder.

POC is the price with maximum volume. A tie goes to the level closer to the center of the profile range. Value area defaults to 70%. Expansion starts at POC and adds the adjacent tick with more volume. If both adjacent ticks have equal volume, both are added. VAH and VAL are the high and low prices of the included set. This is single-tick expansion, not the two-price comparison described in some Market Profile texts.

Snapshot levels include every tick from the lowest traded price to the highest, including zero-volume ticks, so the value-area walk stays contiguous.

### Footprint / volume imprint

Per candle, per price: `bid_volume` is sell-aggressor volume, `ask_volume` is buy-aggressor volume, `delta = ask_volume - bid_volume`.

Defaults: imbalance ratio 3.0 (300%), minimum volume 6, stack length 3, high-volume multiple 2.0.

- Buy imbalance at price `P` when ask volume at `P` is at least `min_volume`, bid volume one tick below is positive, and `ask_vol(P) >= 3 * bid_vol(P - tick)`.
- Sell imbalance at price `P` when bid volume at `P` is at least `min_volume`, ask volume one tick above is positive, and `bid_vol(P) >= 3 * ask_vol(P + tick)`.
- Stacked imbalance: at least 3 consecutive same-side imbalances.
- Unfinished auction: the candle low or high has both bid and ask volume.
- High-volume node: level volume `>= 2 *` average level volume in that candle.

### TPO / Market Profile

Only prints from 09:30 inclusive to 16:15 exclusive America/New_York count. Brackets are 30 minutes from 09:30. Bracket 0 is letter `A`, bracket 1 is `B`, and so on. A bracket records the low and high traded ticks; every tick in that range receives the bracket letter once. Initial Balance is the low and high of brackets `A` and `B`. TPO POC and the 70% TPO value area use the same expansion as volume profile, with TPO counts as weights. The snapshot is the latest session that received an RTH print. At most 10 sessions are retained.

### Big trades

Prints that share instrument, `ts_event`, aggressor, and price are summed until `F_LAST` or until the group key changes. After at least 20 closed groups, the threshold is `max(absolute_size, 99th percentile of the last 500 group sizes)`. Before that, the threshold is the absolute size, default 40. A group at or above the threshold is emitted with side, price, size, timestamp, and whether it was aggregated.

### Sweeps

An open group continues when the instrument and aggressor match and either `ts_event` matches or the previous record did not have `F_LAST` and `ts_recv` is within 5 ms. The group closes on `F_LAST` or when the next trade does not continue it. A sweep requires at least 3 distinct prices and total size at least 8. The event records direction, start price, end price, levels swept, total size, duration (`last ts_recv - first ts_recv`), and whether `F_LAST` was seen. A single-level print is not a sweep. Unclassified aggressor flushes the open group.

### Absorption

Aggressive volume is clustered by instrument, price, and aggressor inside a 2 second window. Default minimum aggressive volume is 25.

A cluster is evaluated on later trades of the same instrument:

- Buy absorption rejects when price falls at least 1 tick from the cluster price.
- Sell absorption rejects when price rises at least 1 tick.
- The cluster is discarded as a break if price extends 2 ticks through the level (`reject_ticks + 1`).
- If the window expires without a rejection, nothing is emitted.

If the resting book has depth, mode is `book_reload`. Displayed size is read on the resting side opposite the aggressor. Reload means displayed size after the rejection is at least 60% of displayed size when the cluster started, and the starting displayed size was positive. Iceberg means aggressive volume is greater than twice the starting displayed size. The event is kept if size reloaded, size remains, or the iceberg test passes.

If the book has no depth, mode is `tbbo_rejection`. Rejection alone is enough; reload and iceberg stay false. This is a volume-versus-rejection proxy, not a reconstructed book.

`AbsorptionDetector::on_sweep` records a pending sweep at the extreme price. If a later trade within `window_ns` rejects by `reject_ticks` without extending `reject_ticks + 1` through the extreme, the detector emits a `SweepAbsorptionEvent` and a matching `AbsorptionEvent` with `from_sweep = true`. Buyer absorption means resting bids absorbed a sell sweep; seller absorption means resting asks absorbed a buy sweep. The zone stays active (`mitigated = false`, `zone_end_ns = null`) until price trades `reject_ticks + 1` through the absorption price. Snapshot field: `sweep_absorptions`.

MBO add/modify/cancel update order state and price-level size. MBO fills increment filled size on the order and do not by themselves rebuild displayed size. MBP-10 non-trade records replace the displayed book from the level snapshot. MBP-1 / TBBO quotes and trades that carry BBO size write a one-level book when L2 depth is absent, and they leave a multi-level MBP-10 book unchanged.

### Options flow

Option trades join to a prior `definition`. Quote preference: BBO on the trade, otherwise the latest option quote.

Classification:

- If Databento `side` is buy or sell, that aggressor is kept. The quote class is still recorded.
- Otherwise, price at or above the ask is buy / `at_or_above_ask`; price at or below the bid is sell / `at_or_below_bid`.
- Strictly inside the spread and above mid is labeled `at_or_above_ask` and buy. Strictly inside and below mid is labeled `at_or_below_bid` and sell.
- Exactly at mid, or no usable quote, uses the tick test. Unchanged price stays unclassified / `mid` or `unknown`.

Premium = `price * size * contract_multiplier`. Block if size `>= 50`. Sweep if the same contract prints again within 50 ms with the same aggressor and combined size at least 20, or if a print of size at least 20 takes the displayed bid or ask size. Each print stores `underlying_price` from the underlying future's last trade so the UI can plot it on the 15-second chart. Resolution prefers `underlying_id`, then an exact `underlying` symbol with a last price, then the front month of the mapped parent root. CME weekly / EOM / serial option codes (`EW`, `EW1`–`EW4`, `E1A`–`E5D`, `QN`, `QNE`, `QN1`–`QN5`, `Q1A`–`Q5D`) map to parent futures `ES` or `NQ`, as do underlyings such as `ESZ6` / `NQZ6`. `notable` is true for blocks, sweeps, or premium `>= 25_000`. The tape keeps the latest 50,000 prints so a multi-day window is not truncated to a short tail. A snapshot filters the tape to prints whose parent root, underlying, or symbol maps to the requested root. On the chart, notable prints draw larger; other prints in the visible window still draw as smaller markers. If `underlying_price` is missing, the UI uses the close of the nearest 15-second candle.

### GEX

Open interest comes from statistics. Mark price is the quote mid if positive, otherwise the last trade. IV is solved from that mark with Newton steps and a bisection fallback, seed clamped to `[0.05, 1.5]`, search range `[1e-4, 5.0]`. If the solver fails, IV stays at the previous value or 0.20. Time is `(expiration - now) / (365.25 * 86400 * 1e9)`. Contracts with non-positive time, non-positive open interest, or missing strike/expiration are skipped.

Black-76, used by default for `GLBX.MDP3`:

```
d1 = [ln(F/K) + 0.5 σ² T] / (σ √T)
gamma = e^(-rT) φ(d1) / (F σ √T)
```

Black-Scholes, for `OPRA.PILLAR` when that model is selected:

```
d1 = [ln(S/K) + (r - q + 0.5 σ²) T] / (σ √T)
gamma = e^(-qT) φ(d1) / (S σ √T)
```

The engine uses `r = 0.04` and `q = 0.015`.

Dollar gamma for a 1% move:

```
GEX = gamma * open_interest * multiplier * spot² * 0.01
```

Dealer convention, default `calls_positive_puts_negative`: call GEX is positive, put GEX is negative. Alternatives: `dealers_short_all` (both negative) and `dealers_long_all` (both positive). Open interest does not identify the holder. The snapshot includes the assumption text.

Net GEX at a strike sums signed call and put contributions. Total net GEX sums strikes. Zero gamma searches spot from 90% to 110% in 80 steps, keeps the sign change closest to spot, and refines it by bisection. Call wall is the strike at or above spot with the largest absolute call GEX. Put wall is the strike at or below spot with the largest absolute put GEX. Snapshot GEX is filtered to the requested root, so an NQ snapshot does not inherit ES option strikes. `GexProfile.levels` carries labelled chart lines: `call_wall`, `put_wall`, `gamma_flip`, and every remaining strike with non-zero net GEX, ranked by absolute net GEX. Labels look like `CALL WALL · 6400 · +$1.8B`, `PUT WALL · 6300 · -$1.4B`, `GAMMA FLIP · 6345`, and `GEX · 6375 · -$5.1M`.

## HTTP API and WebSocket

| Route | Behavior |
| --- | --- |
| `GET /api/health` | `{"ok": true}` |
| `GET /api/status` | `mode`, `source`, `databento_configured`, `note`, `symbols`, `last_ts`, `range`, `loading`, `candle_limit`, `progress_stage`, `chunks_completed`, `chunks_total`, `cache_hit`, `cache_enabled`, `cache_dir`, `error`, `loads` |
| `GET /api/snapshot?symbol=NQ&candles=400&range=1d` | `mode`, `source`, `note`, `range`, `bar_secs`, `loading`, progress fields, `snapshot`. Default symbol is `NQ`. `candles` is clamped to 20..=45,000. `range` accepts presets (`6h`, `1d`, `3d`, `7d`) and custom labels such as `12h` or `2d`. `lookback_hours` overrides `range`. `bar_secs` selects the returned candle width (`15`, `60`, `5s`, `2m`). Starts a background load when needed and returns immediately. While that load is still running, `snapshot` contains the candles from the chunks already ingested. Unknown symbol returns 404 after load. |
| `GET /api/history?symbol=NQ&range=7d` | Loads the requested lookback (Databento re-fetch when needed) and returns the snapshot envelope. `refresh=true` or `cache=false` bypasses the disk cache. The UI shows a loading banner while this request is in flight. |
| `GET /api/orderflow?symbol=NQ&depth=10&trades=100` | Front-month book depth and recent trades, newest first. Depth is clamped to 1–50; trades to 0–200. `l1_only` is true when the book has only top-of-book depth. |
| `GET /api/cache` | `{enabled, dir, ttl_secs}` |
| `POST /api/cache` | Body `{"enabled":true|false}` and/or `{"clear":true}` |
| `POST /api/mode` | Body `{"mode":"historical"}` or `{"mode":"live"}`, optional `symbol`. Returns the same envelope as snapshot. |
| `GET /api/ws` | WebSocket. On connect or when the client sends `{"symbol":"NQ"}`, the server sends one full `{"type":"snapshot","seq","symbol","data",...}`. While mode is live, later updates are compact `{"type":"delta","seq","symbol",...}` frames with the last 1–3 candles, scalars, and new/updated event tails. `volume_profile`, `gex`, and `tpo` ride along only when they change, and no more often than every 3 seconds. Unchanged ticks send nothing. A `seq` gap makes the client request a fresh snapshot. `/api/snapshot` and `/api/history` stay full REST envelopes. HTTP JSON responses are gzip/br compressed. Snapshots include `sweep_absorptions`, options `underlying_price` / `notable`, and `gex.levels`. |
| `/` and static files | UI |

`source` is `sample`, `dbn`, or `databento`. The UI shows Source as `simulated` when mode is live and source is sample.

CORS is permissive. There is no authentication.

## CLI

```bash
cargo run -p flow-server -- serve --host 127.0.0.1 --port 8080
cargo run -p flow-server -- serve --sample --days 7
cargo run -p flow-server -- serve --dbn path/to/file.dbn.zst --dbn path/to/defs.dbn
cargo run -p flow-server -- historical --symbol ES --sample
cargo run -p flow-server -- historical --symbol ES --dataset GLBX.MDP3 --start 2026-12-18T14:30:00Z --end 2026-12-18T16:30:00Z
cargo run -p flow-server -- live --symbol ES --sample --limit 30
```

`serve` defaults: host `0.0.0.0`, port `8080`, lookback 1 hour, startup symbol `NQ`, mode `live`. `--days` / `--hours` set the historical lookback up to 7 days. Disk cache is on by default: `--cache` / `--cache=true|false`, `--no-cache`, `--cache-dir`, `--cache-ttl-secs`. Env overrides: `FLOWLINE_CACHE=0|1`, `FLOWLINE_CACHE_DIR`, `FLOWLINE_CACHE_TTL_SECS`. Default cache directory is `$HOME/.cache/flowline`. Completed past-day chunks stay cached; today's partial chunk expires after the TTL. `historical` defaults: symbol `ES`, dataset `GLBX.MDP3`. If start/end are omitted and Databento is used, the window is the selected lookback ending at the latest active Globex session. `live` defaults: symbol `ES`, dataset `GLBX.MDP3`, limit 20. Both `historical` and `live` print a JSON summary and exit.

Environment:

| Variable | Meaning |
| --- | --- |
| `DATABENTO_API_KEY` | Optional. Empty or unset means sample mode. Read by the Databento client via `key_from_env` and by `api_key_present`. |
| `RUST_LOG` | tracing filter. The binary defaults the `flowline` target to info. |
| `FLOWLINE_CACHE` | `0`/`1` disk-cache toggle when CLI flags are omitted. |
| `FLOWLINE_CACHE_DIR` | Cache directory override. |
| `FLOWLINE_CACHE_TTL_SECS` | Intraday cache TTL in seconds. Default 300. |
| `FLOWLINE_LIVE_DEPTH` | Optional live depth schema. `mbp-1` starts the live session on mbp-1 instead of mbp-10. Unauthorized mbp-10 still falls back automatically. |

Do not commit `.env`, API keys, or `.dbn` files. `.gitignore` already excludes them.

## Build, test, run

Rust edition 2021. Use a current stable toolchain.

```bash
cargo build -p flow-server --release
RUSTFLAGS="-D warnings" cargo test
cargo run -p flow-server -- serve --host 127.0.0.1 --port 8080 --sample
```

There is no separate clippy or rustfmt gate in CI. Keep `cargo test` warning-free under `RUSTFLAGS="-D warnings"`. After analytics changes, run the unit tests in `flow-core`, `tests/pipeline.rs`, and `crates/flow-server/tests/cli_sample.rs`.

UI changes need a browser check of historical sample, live simulated ticks, ES and NQ, volume profile labels, TPO, options tape, GEX, and the on-chart overlays (sweep-absorption, options markers, labelled GEX lines, layer toggles, hover tooltips). Confirm labels do not overlap or clip. Static hosting can be checked by serving `public/` and confirming the page falls back when `/api/health` is absent.

## Invariants and pitfalls

- Convert prices with `price_to_f64` / `f64_to_price`. Do not treat raw DBN prices as decimals.
- Group multi-message trades with `ts_event` and `F_LAST`. Splitting a sweep into independent prints changes sweep and big-trade results.
- Load definitions before trades. The sample generator sorts definitions first; DBN and Databento loaders do the same. Databento definition snapshots sit at UTC midnight Monday through Friday, so a historical window that starts later in the day must still request definitions from that midnight.
- Snapshot root selection prefers the outright future with the most volume, then the nearest expiration. A Databento parent request such as `NQ.FUT` includes deferred months, so the first definition is often not the front month.
- Volume-profile days are UTC days, not exchange session dates. TPO sessions are America/New_York dates.
- Candle buy/sell volume ignores unclassified prints. Volume profile and footprint split unclassified size in half.
- Historical mode after a live session reloads the sample/DBN tape or restores the cached lookback engine. Databento history is not kept as a raw tick tape in RAM.
- Finished candles store one compact footprint cell vec (`tick`, `bid`, `ask`). Snapshot JSON still emits `levels` and `rows` for the requested window.
- Live WebSocket clients subscribe per symbol. After the initial snapshot, the server emits incremental `delta` frames and skips idle ticks. The UI still uses `GET /api/snapshot` for REST loads and seq-gap recovery.
- `public/` and `crates/flow-server/static/` can drift. Change both, including `imprint.js`.
- Tick-interval grouping for Volume Imprint is client-side. Snapshots keep raw tick rows so Auto / 1 / 2 / 4 / 8 / 16 can change without a re-fetch.
- `docs/RESEARCH.md` records the design. A few implemented thresholds differ from that note: sweeps require 3 levels, and inside-spread option prints away from mid are labeled with the ask or bid class. Follow this file and the tests.
- Do not add a required API key. Sample mode is the default and the fallback.
- Do not log or commit `DATABENTO_API_KEY`.

## Extension points

- New analytics: add a module in `flow-core`, feed it from `AnalyticsEngine::on_trade` or `on_event`, and expose the result on `Snapshot`. Add a unit test with a planted tape.
- New schema: map it in `dbn_map.rs` to an existing `MarketEvent`, or add a variant and handle it in the engine.
- New dataset or OPRA live support: `LiveFeed` and `fetch_historical_bundle` already take a dataset string. The serve loop currently hardcodes `GLBX.MDP3`. Select `PricingModel` with `model_for_dataset`.
- Thresholds: change `EngineConfig` defaults rather than scattering constants.
- UI panels: `crates/flow-server/static/app.js` renders one `Snapshot`. Keep field names stable or update the static sample JSON.
