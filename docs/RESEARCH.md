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

Each 15-second candle stores bid volume (sell aggressor) and ask volume (buy aggressor) at every traded price.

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
