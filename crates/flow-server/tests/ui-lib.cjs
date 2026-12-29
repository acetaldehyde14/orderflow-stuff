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

const series = [
  { start_ns: 1, close: 10, volume: 1, high: 10, low: 9 },
  { start_ns: 2, close: 11, volume: 2, high: 11, low: 10 },
];
const fp0 = lib.candleSeriesFingerprint(series);
series[1].close = 11.25;
const fp1 = lib.candleSeriesFingerprint(series);
assert.notEqual(fp0, fp1);

const cacheKeyA = `1|heikin|15|1d|${fp0}`;
const cacheKeyB = `2|heikin|15|1d|${fp0}`;
assert.notEqual(cacheKeyA, cacheKeyB);

const vwapSnap = {
  candles: [
    { start_ns: 1e18, high: 10, low: 8, close: 9, volume: 10 },
    { start_ns: 1e18 + 1e12, high: 11, low: 9, close: 10, volume: 10 },
  ],
};
const v = lib.computeSessionVwap(vwapSnap.candles);
assert.ok(v.vwap[1] > 0);

assert.equal(lib.validateAlert({ type: "price_above", symbol: "ES", level: 100, since: 1 }).symbol, "ES");
assert.equal(lib.validateAlert({ type: "big", symbol: "NQ", bigOffset: 4, sweepOffset: 2 }).bigOffset, 4);
assert.equal(lib.validateAlert({ type: "price_above", symbol: "ES", level: null, since: 1 }), null);
assert.equal(lib.validateWorkspace(null), null);
assert.equal(lib.validateWorkspace([]), null);

const ws = lib.validateWorkspace({
  name: "T",
  symbol: "NQ",
  chartType: "heikin",
  indicators: { sma20: true },
  layers: { "show-big": false },
  drawings: [],
  barSecs: 60,
  range: "3d",
});
assert.equal(ws.symbol, "NQ");
assert.equal(ws.barSecs, 60);

console.log("ui-lib.cjs passed");