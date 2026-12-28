// node crates/flow-server/tests/ui-lib.cjs
const lib = require("../static/chart-lib.js");
const assert = require("node:assert/strict");

const c1 = { open: 100, high: 101, low: 99, close: 100.5, volume: 10, delta: 2, min_delta: 0, max_delta: 2 };
const c2 = { open: 100.5, high: 102, low: 100, close: 101, volume: 8, delta: -1, min_delta: -3, max_delta: 1 };
const last = { ...c1, delta: 2, min_delta: 2, max_delta: 2 };
lib.mergeCandleDeltaExtrema(last, c2);
assert.equal(last.min_delta, -1);
assert.equal(last.max_delta, 3);

const cfg = lib.footprintLevelsFromConfig(
  { footprint: { tick_size: 0.25, rows: [[100, 1, 0], [100.25, 0, 4]] } },
  { pct: 300, minVol: 6 },
);
assert.equal(cfg[1].buy_imbalance, false);
assert.equal(
  lib.footprintLevelsFromConfig(
    { footprint: { tick_size: 0.25, rows: [[100, 1, 0], [100.25, 0, 30]] } },
    { pct: 300, minVol: 6 },
  )[1].buy_imbalance,
  true,
);

const snap = {
  last_ts: 1e15,
  candles: [
    { start_ns: 1e15 - 100e9, volume: 1 },
    { start_ns: 1e15 - 50e9, volume: 1 },
    { start_ns: 1e15, volume: 1 },
  ],
  sweeps: [{ ts_event: 1e15 - 80e9 }, { ts_event: 1e15 - 10e9 }, { ts_event: 1e15 }],
  big_trades: [{ ts_event: 1e15 - 200e9 }, { ts_event: 1e15 - 5e9 }],
};
const hours = 1;
const limit = 45000;
const meta = lib.rangeWindowMeta(snap.candles, snap.last_ts, hours, limit);
const full = lib.buildRangedSnapshotView(snap, meta.startNs, meta.first);
assert.equal(full.sweeps.length, 3);
assert.ok(full.big_trades.length >= 1);

const t0 = lib.trimSnapshotIncremental(snap, "1h", hours, limit, null);
const t1 = lib.trimSnapshotIncremental(snap, "1h", hours, limit, t0);
assert.equal(t1.view.sweeps.length, t0.view.sweeps.length);

const base = JSON.parse(JSON.stringify(snap));
lib.trimBaseSnapshotToRange(base, hours, limit);
assert.ok(base.candles.length <= snap.candles.length);
assert.ok((base.sweeps || []).every((e) => e.ts_event >= meta.startNs));

const vwapSnap = {
  candles: [
    { start_ns: 1, high: 10, low: 8, close: 9, volume: 10 },
    { start_ns: 2, high: 11, low: 9, close: 10, volume: 10 },
  ],
};
const v = lib.computeSessionVwap(vwapSnap.candles);
assert.ok(v.vwap[1] > 0);

const alert = lib.validateAlert({ type: "price_above", symbol: "ES", level: 100, since: 1 });
assert.equal(alert.symbol, "ES");

console.log("ui-lib.cjs passed");