# Research notes

Findings used to design Flowline. Verified against the official Databento Rust client, DBN crate docs, and Databento schema conventions as of December 2026.

## Databento Rust SDK

- Current crate: [`databento` 0.65.1](https://crates.io/crates/databento), published 2026-12-15. It re-exports the DBN types (`databento::dbn`, currently aligned with `dbn` 0.78.0).
- Default features enable both `historical` and `live`. TLS uses rustls via reqwest.
- API key: `DATABENTO_API_KEY`. Builders expose `key_from_env()`.

### HistoricalClient

[`HistoricalClient::builder().key_from_env()?.build()?`](https://docs.rs/databento/latest/databento/historical/struct.ClientBuilder.html) is synchronous. Data access is through subclients:

- `timeseries().get_range(&GetRangeParams)` returns an async DBN decoder.
- `timeseries().get_range_to_file(...)` writes a local DBN file and returns a decoder over that file.
- `metadata()`, `symbology()`, and `batch()` cover the rest of the Historical HTTP API.

Typical request fields: `dataset`, `schema`, `symbols`, `stype_in`, and a datetime range. Parent symbology such as `ES.FUT` / `ES.OPT` expands to the product family.

### Local DBN files

The DBN decoder reads both `.dbn` and `.dbn.zst`:

```rust
use dbn::decode::{DbnDecoder, DecodeRecordRef, DbnMetadata};
let mut decoder = DbnDecoder::from_zstd_file("file.dbn.zst")?;
while let Some(rec) = decoder.decode_record_ref()? {
    // rec.get::<TradeMsg>(), Mbp10Msg, MboMsg, InstrumentDefMsg, StatMsg, ...
}
```

`DbnDecoder::from_file` reads uncompressed `.dbn`. Mixed-schema files are decoded with `decode_record_ref` and downcast by record type.

### LiveClient

[`LiveClient`](https://docs.rs/databento/latest/databento/live/struct.Client.html) is dataset-scoped and async:

```rust
let mut client = LiveClient::builder()
    .key_from_env()?
    .dataset("GLBX.MDP3")
    .build()
    .await?;
client.subscribe(Subscription::builder().symbols("ES.FUT").schema(Schema::Trades).stype_in(SType::Parent).build()).await?;
client.start().await?;
while let Some(rec) = client.next_record().await? { /* rec.get::<TradeMsg>() */ }
```

`Subscription` may set `start` for intraday replay and `use_snapshot` for MBO book recovery. One live client talks to one dataset, so `GLBX.MDP3` and `OPRA.PILLAR` need separate sessions.

## DBN conventions

Sources: [common fields](https://databento.com/docs/conventions/common-fields-enums-types), [MBO](https://databento.com/docs/schemas/mbo), [MBP-10](https://databento.com/docs/schemas/mbp-10), [TBBO](https://databento.com/docs/schemas/tbbo), [definitions](https://databento.com/docs/schemas/instrument-definitions), [statistics](https://databento.com/docs/schemas/statistics).

| Item | Convention |
| --- | --- |
| Price | Signed `i64`, `decimal = raw / 1e9`. `UNDEF_PRICE = i64::MAX`. |
| `FIXED_PRICE_SCALE` | `1_000_000_000` |
| `ts_event` | Matching-engine timestamp, UNIX nanoseconds, in the record header. |
| `ts_recv` | Capture-server receive timestamp, UNIX nanoseconds. |
| `side` | `'A'` ask/sell, `'B'` bid/buy, `'N'` none. On a trade, side is the **aggressor**. |
| `action` | `'A'` add, `'C'` cancel, `'M'` modify, `'R'` clear, `'T'` trade, `'F'` fill, `'N'` none. |
| `flags` | Bit field. Test with AND, never equality. |
| `F_LAST` | `1 << 7` (128). Last record of one venue event for an `instrument_id`. Rust: `flags.is_last()`. |

Schemas used here:

- `mbo`: order-level book. Includes `order_id`. Actions include trade and fill.
- `mbp-10`: top 10 price levels after each event. Rust stores `levels: [BidAskPair; 10]`.
- `mbp-1` / `tbbo`: top of book. TBBO is trades with the BBO immediately before the trade; `action` is always `'T'`.
- `trades`: MBP-0 trade prints.
- `ohlcv-1s`: one-second bars, useful as a coarse seed, not a substitute for trade-side analytics.
- `definition`: `raw_symbol`, `instrument_class` (`C`/`P`/`F`), `strike_price`, `expiration`, `underlying`, `underlying_id`, `contract_multiplier`, `min_price_increment`.
- `statistics`: `stat_type = 9` is open interest (`quantity`). `stat_type = 3` is settlement.

`F_LAST` is required for sweep detection. A marketable order that walks several prices is published as several trade records that share `ts_event` and finish on the record with `F_LAST` set. Treating each print as an independent trade splits one sweep into unrelated fills.

## Microstructure definitions

### Order-flow sweeps

A sweep is an aggressive event that consumes two or more price levels in one direction. Detection:

1. Group trade/fill records by `instrument_id` until `F_LAST`, or until `ts_event` changes.
2. If `F_LAST` is absent, fall back to a burst window (default 5 ms) with the same aggressor.
3. Require one aggressor side and at least `min_levels` distinct prices.
4. Record direction, start/end price, levels swept, total size, and duration (`ts_recv` span, or `ts_event` if receive time is unusable).

### Absorption and icebergs

Absorption is heavy aggressive volume at a price that does not break, while resting liquidity holds or reloads.

- **MBO / MBP-10:** track displayed size at the hit price before the aggressive event. After the event, if price does not trade through and displayed size is restored (reload) or never depleted in proportion to traded volume, flag absorption. On MBO, a refill of the same `order_id` after a fill is a native iceberg clue; traded size much larger than displayed size is the general iceberg clue.
- **TBBO / trades proxy:** cluster aggressive volume at one price, then require rejection — subsequent prints reverse by at least one tick and the level is not accepted. This is a volume-versus-rejection proxy, not a book reconstruction.

### Footprint / volume imprint

Each 15-second candle stores bid volume (sell aggressor) and ask volume (buy aggressor) at every traded price. Snapshots also carry compact `[price, bid_vol, ask_vol]` rows, per-bar POC / 70% value area, and the intrabar minimum and maximum running delta. Schema version 2 marks this payload so a stale cache without rows can be rebuilt.

The chart Volume Imprint follows [MotiveWave](https://docs.motivewave.com/user-guide/volume-order-flow-analysis-guide/volume-imprint): Bid/Ask, Ladder, Profile, Delta, and Volume modes; client-side tick-interval grouping (`Auto`, 1, 2, 4, 8, 16); delta-intensity shading; naked POC lines; diagonal imbalances with a delta filter; stacked support/resistance; absorption outlines; a right-hand summary profile; and a bottom totals table (`Vol`, `AVAP`, `Delta`, `Cum Δ`, `Δ %`, `Min Δ`, `Max Δ`).

Diagonal imbalance, industry convention:

- Buy imbalance at `P` when `ask_vol(P) / bid_vol(P - tick) >= 3.0` and `ask_vol(P) >= min_volume`.
- Sell imbalance at `P` when `bid_vol(P) / ask_vol(P + tick) >= 3.0` and `bid_vol(P) >= min_volume`.

The diagonal is used because aggressive buyers lift the ask while aggressive sellers hit the bid one tick below. Stacked imbalances are three or more consecutive same-side imbalances.

Unfinished auction: both bid and ask volume are non-zero at the candle high or low. High-volume node: a level whose volume is at least 2× the candle’s average level volume.

### Volume profile

Trailing window default is 7 days, binned by tick size.

- POC: price with maximum total volume. Ties break toward the center of the profile range.
- Value area: 70% of total volume. Start at POC and expand one tick at a time toward the adjacent side with more volume until cumulative volume reaches 70%. VAH/VAL are the high and low prices of that set.
- Each level also stores buy volume, sell volume, and delta.

Classic Market Profile texts also describe a dual-price expansion (compare the next two prices above versus below). Flowline uses the single-tick expansion, which is the common implementation in current volume-profile tools, and documents that choice.

### TPO / Market Profile

- Session: CME equity-index RTH, 09:30–16:15 America/New_York.
- Bracket: 30 minutes. Letters `A`, `B`, `C`, … mark each bracket in which a price traded.
- A TPO is counted once per price per bracket if the bracket’s traded range covers that price.
- Initial Balance: high and low of the first two brackets (`A` and `B`), 09:30–10:30 ET.
- TPO POC and 70% TPO value area use the same expansion rule as volume profile, with TPO counts in place of volume.

### Options flow

Join option trades to `definition` (strike, expiration, call/put, underlying, multiplier) and to the BBO from TBBO/MBP-1.

Lee-Ready / quote rule:

1. Trade at or above the ask → buyer aggressor.
2. Trade at or below the bid → seller aggressor.
3. Trade strictly inside the spread, above mid → buyer; below mid → seller.
4. Trade at mid, or missing quote → tick test versus the previous trade price; unchanged tick stays unclassified.

If Databento `side` is `'B'` or `'A'`, that aggressor is preferred and the quote rule is stored as a cross-check.

Notional premium = `price × size × contract_multiplier`. A print is a block when size exceeds the configured threshold. An options sweep is a same-contract, same-aggressor burst that lifts/hits through the quote or prints repeatedly inside a short window (default 50 ms) with elevated size.

### GEX

Open interest comes from `statistics` (`stat_type = 9`). Implied volatility is solved from the option mid (or last) with Newton-Raphson and a bisection fallback.

**Black-76** (CME futures options, `GLBX.MDP3`):

```
d1 = [ln(F/K) + ½ σ² T] / (σ √T)
d2 = d1 − σ √T
C  = e^(−rT) [F N(d1) − K N(d2)]
P  = e^(−rT) [K N(−d2) − F N(−d1)]
Γ  = e^(−rT) φ(d1) / (F σ √T)
vega = e^(−rT) F φ(d1) √T
```

**Black-Scholes-Merton** (equity/index options, `OPRA.PILLAR`):

```
d1 = [ln(S/K) + (r − q + ½ σ²) T] / (σ √T)
Γ  = e^(−qT) φ(d1) / (S σ √T)
```

Dollar gamma for a 1% underlying move:

```
GEX_contract = Γ × OI × multiplier × S² × 0.01
```

Net GEX at a strike sums signed call and put contributions. Total net GEX sums strikes.

**Dealer-positioning assumption (configurable, default `calls_positive_puts_negative`):** public open interest does not say who is long. The default public-GEX convention treats dealers as long calls and short puts, so call gamma is positive and put gamma is negative. This is an assumption, not an observation. Alternative conventions: `dealers_short_all` (both sides negative) and `dealers_long_all`.

Zero-gamma / gamma-flip: reprice each contract’s gamma on a spot grid with sticky-strike IV, sum net GEX, and take the sign change nearest spot, refined by bisection. Call wall: strike at or above spot with the largest call-side GEX. Put wall: strike at or below spot with the largest put-side GEX.

## Professional order-flow chart conventions

These notes record how Quantower, ATAS, MotiveWave, and FLW present the same studies Flowline now draws on the main 15-second chart. They inform marker shape, color, hover detail, and layer toggles. Detection thresholds in `AGENTS.md` remain the implementation source of truth.

### Trader workflow takeaways

Professional order-flow traders do not treat a sweep, a large print, or a GEX strike as a standalone signal. The chart is a stacked read:

1. **Location first.** Auction Market Theory, as taught by [FLW](https://orderflw.com/education/amt), starts with where the market is doing business: value area, POC, and session structure from volume profile and TPO. A marker away from value is a different trade from the same marker at VAH, VAL, or a GEX wall.
2. **Then participation.** Footprint / cluster charts show bid × ask at each price. [Quantower Cluster Chart](https://help.quantower.com/quantower/analytics-panels/chart/volume-analysis-tools/cluster-chart) and [MotiveWave Volume Imprint](https://docs.motivewave.com/user-guide/volume-order-flow-analysis-guide/volume-imprint) put that imprint on the candle itself so the trader can see whether aggression was accepted.
3. **Then the abnormal event.** Sweeps, Power Trades, Big Trades, and options prints answer “did someone just take liquidity?” Absorption answers “did that aggression achieve anything?”
4. **Then the options overlay.** Notable call/put flow is plotted at the underlying timestamp and price, while GEX walls and the gamma flip sit as labelled horizontal references for the volatility regime.

FLW’s [Delta Dynamics](https://orderflw.com/delta-dynamics) frames the same process as three questions: where is the market doing business, what is happening inside the move, and which references matter this session. Flowline’s layer toggles exist so those questions can be stacked or decluttered independently.

### Quantower

- **Cluster chart** is Quantower’s footprint: single, double, or imbalance views of volume, delta, and bid/ask at each price inside the bar. Imbalance view puts sell volume on the left and buy volume on the right.
- **[Power Trades](https://help.quantower.com/quantower/analytics-panels/chart/power-trades)** marks zones where a large volume prints in a very short window. Zones can be colored by delta sign. High absolute delta raises the chance of a reversal — the same idea as a sweep that fails to extend.
- **[DOM Surface](https://help.quantower.com/quantower/analytics-panels/dom-surface)** is a heatmap of resting liquidity. High displayed size is treated as a magnet and as the passive side that can absorb aggressive flow.
- Visual convention used by Quantower-oriented order-flow add-ons: a bubble for one large print, a diamond for an aggression cluster, and a horizontal bar for absorption (size traded into a price that did not move). Flowline follows that split: big-trade bubbles, sweep-absorption bubbles scaled by absorbed contracts, and a faint absorption zone extending forward until mitigation.

### ATAS

- **[Order Flow Indicator](https://atas.net/trading-indicators/)** draws executed trades on the chart as colored circles or diamonds, sized by volume, with aggregation so the tape does not bury the candles.
- **[Cluster Search](https://help.atas.net/en/support/solutions/articles/72000602240-cluster-search)** highlights footprint cells that match volume, delta, bid/ask, or POC filters, with marker size scaled to cluster strength.
- **[Big Trades](https://atas.net/trading-indicators/)** reassembles fragmented aggressive orders and can draw horizontal support/resistance from those prints.
- **[Absorption](https://help.atas.net/en/articles/17218553-absorption)** finds stacked footprint imbalance that holds as support or resistance. Visualization uses a bullish color, a bearish color, and a line width — horizontal levels, not a separate panel.
- **[Sweeps Tracker](https://atas.net/trading-indicators/)** (MBO bundle) reassembles an aggressive multi-level take of the book. ATAS notes that large sweep zones often become support or resistance on the retest. Flowline therefore links a completed sweep to a later rejection and keeps the absorption zone until price trades through it.
- Volume Profile and TPO sit beside the candles with POC, VAH, and VAL. ATAS teaching material treats a footprint absorption test of those levels as the confirmation, not the profile alone.

### MotiveWave

- **[Volume Imprint](https://docs.motivewave.com/user-guide/volume-order-flow-analysis-guide/volume-imprint)** offers Profile, Bid/Ask, Ladder, Delta, and Volume views, plus an optional summary profile on the right of the chart. Flowline draws those modes on the 15-second chart, with tick-interval grouping, naked POC lines, imbalance/absorption outlines, a summary ladder or profile, and a totals table. The 7-day volume profile pane remains the multi-session context.
- **Absorption** is defined as a bid or ask imbalance followed by an X-tick reversal. Buy absorption is outlined in green; sell absorption is outlined in red. Optional support/resistance lines extend from the imbalance.
- **Big Trades** plots historical prints above a size threshold as circles (or rectangles), colored by at-ask versus at-bid, with larger trades drawn on top.
- MotiveWave’s study list also includes TPO, Volume Profile, Delta, CVD, and DOM history. The professional layout keeps those as toggleable studies on one workspace rather than forcing every layer on at once.

### FLW / orderflw.com

- [FLW](https://orderflw.com/) teaches Auction Market Theory, Market Profile, and order flow as one process: balance versus discovery, then the tape inside the candle.
- Order-flow studies named on the site include absorption, aggression, tape, CVD divergence, and DOM extensions. Absorption is “absorbed effort”: aggressive volume that does not produce continuation.
- Delta Dynamics colors candles by delta and flags extreme delta, finished auctions, delta flips, and divergence. A marker is context for a planned level, not a trade by itself.
- FLW does not publish a GEX product. Flowline still draws GEX on the futures chart because ES/NQ traders commonly read dealer gamma next to the same 15-second auction.

### Options flow and GEX on the price chart

Options-flow desks plot unusual prints on the underlying chart at the trade time, not only in a tape. Readable conventions:

- Calls versus puts use distinct color and shape (for example an up marker for calls and a down marker for puts).
- Aggression is encoded separately from contract type: lifting the offer is bullish aggression; hitting the bid is bearish aggression.
- Hover detail carries strike, expiry, call/put, size, aggression, and notional premium. Highlighting the strike on hover ties the print back to the GEX ladder.

GEX platforms that overlay futures or index charts — including labelled-line tools such as [Alertsify GEX levels](https://alertsify.com/charts/gex-levels) and [StrikeChart](https://strikegex.com/docs/strikechart) — converge on the same three references:

- **Call wall:** strike with the largest positive (call-side) GEX, treated as gamma resistance / pin risk above or near spot.
- **Put wall:** strike with the largest negative (put-side) GEX, treated as gamma support below or near spot.
- **Gamma flip / zero gamma:** spot where net dealer gamma changes sign. Above the flip, hedging tends to dampen moves; below it, hedging tends to amplify them.

Each line needs a non-overlapping label (`CALL WALL · 6400 · +$1.8B`, `GAMMA FLIP · 6345`, `PUT WALL · 6300 · -$1.4B`) and a distinct stroke so the trader can read regime without opening a separate GEX panel. Secondary strikes inside the visible price range are thinner dashed lines, colored by the sign of net GEX, and labelled `GEX · 6375 · +$42.5M` when the label does not collide.

### Flowline on-chart mapping

| Study | On-chart treatment |
| --- | --- |
| Sweep absorbed | Bubble at the absorption price and bar, colored by buyer vs seller absorption, radius scaled by absorbed contracts. Optional translucent zone from the event until mitigation. Tooltip: swept levels, absorbed contracts, side, timestamp. |
| Cluster absorption | Same bubble/zone language when the event is not already represented by a linked sweep. |
| Options flow | Distinct call/put markers at the underlying timestamp and price. Tooltip: strike, expiry, C/P, size, aggression, premium. Hover can emphasize the strike. |
| GEX | Full-width labelled horizontals for gamma flip, call wall, put wall, plus every active strike in the visible price range. Lines stay edge-to-edge under zoom and pan. |
| Chart navigation | Wheel/pinch zoom, drag pan, price-axis Y stretch, crosshair with OHLCV readout, Reset/Follow, and a bottom America/New_York timescale. Live ticks keep the user's viewport unless auto-follow is pinned to the right edge. |
| Big trades | Size-scaled bubbles, buy vs sell color. |
| Footprint | Latest-candle imprint remains available; candle delta can be read with the overlay stack. |
| 7-day volume profile / TPO | Pane toggles plus POC / VAH / VAL and TPO IB / POC references on the main chart. |

Historical snapshots and live WebSocket payloads carry the same `sweep_absorptions`, `options_flow` (including `underlying_price`), and `gex.levels` fields so the chart does not special-case sample replay versus simulated or Databento live ticks.

## Sources

- [databento crate](https://crates.io/crates/databento)
- [databento 0.65.1 docs](https://docs.rs/databento/latest/databento/)
- [HistoricalClient builder](https://docs.rs/databento/latest/databento/historical/struct.ClientBuilder.html)
- [LiveClient](https://docs.rs/databento/latest/databento/live/struct.Client.html)
- [DBN decode](https://docs.rs/dbn/latest/dbn/decode/index.html)
- [Common DBN fields](https://databento.com/docs/conventions/common-fields-enums-types)
- [MBO schema](https://databento.com/docs/schemas/mbo)
- [MBP-10 schema](https://databento.com/docs/schemas/mbp-10)
- [TBBO schema](https://databento.com/docs/schemas/tbbo)
- [Instrument definitions](https://databento.com/docs/schemas/instrument-definitions)
- [Statistics schema](https://databento.com/docs/schemas/statistics)
- [FlagSet::is_last](https://docs.rs/dbn/latest/dbn/flags/struct.FlagSet.html)
- [Quantower Cluster chart](https://help.quantower.com/quantower/analytics-panels/chart/volume-analysis-tools/cluster-chart)
- [Quantower Power Trades](https://help.quantower.com/quantower/analytics-panels/chart/power-trades)
- [Quantower DOM Surface](https://help.quantower.com/quantower/analytics-panels/dom-surface)
- [ATAS trading indicators](https://atas.net/trading-indicators/)
- [ATAS Cluster Search](https://help.atas.net/en/support/solutions/articles/72000602240-cluster-search)
- [ATAS Absorption](https://help.atas.net/en/articles/17218553-absorption)
- [ATAS Volume Profile](https://learn.atas.net/volume-basics/atas-volume-core/l2-4-volume-profile-atas)
- [MotiveWave Volume and Order Flow introduction](https://docs.motivewave.com/user-guide/volume-order-flow-analysis-guide/introduction)
- [MotiveWave Volume Imprint](https://docs.motivewave.com/user-guide/volume-order-flow-analysis-guide/volume-imprint)
- [MotiveWave Volume and Order Flow Analysis guide](https://www.motivewave.com/guides/MotiveWave_Volume_Analysis_Version_6.pdf)
- [FLW](https://orderflw.com/)
- [FLW Auction Market Theory](https://orderflw.com/education/amt)
- [FLW Delta Dynamics](https://orderflw.com/delta-dynamics)
- [Alertsify GEX levels](https://alertsify.com/charts/gex-levels)
- [StrikeChart levels on price](https://strikegex.com/docs/strikechart)
