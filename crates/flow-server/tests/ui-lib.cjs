// node crates/flow-server/tests/ui-lib.cjs
const lib = require("../static/chart-lib.js");
const assert = require("node:assert/strict");

const c1 = { open: 100, high: 101, low: 99, close: 100.5, volume: 10, delta: 2, min_delta: 0, max_delta: 2 };
const c2 = { open: 100.5, high: 102, low: 100, close: 101, volume: 8, delta: -1, min_delta: -3, max_delta: 1 };
const last = { ...c1, delta: 2, min_delta: 2, max_delta: 2 };
lib.mergeCandleDeltaExtrema(last, c2);
assert.equal(last.min_delta, -1);
assert.equal(last.max_delta, 3);

const ha = lib.heikinAshiCandles([{ open: 10, high: 12, low: 9, close: 11 }]);
assert.ok(ha[0].close > 0);

const sma = lib.computeSma([{ close: 1 }, { close: 2 }, { close: 3 }, { close: 4 }], 2);
assert.equal(sma[1], 1.5);
assert.equal(sma[3], 3.5);

const cfg = lib.footprintLevelsFromConfig(
  { footprint: { tick_size: 0.25, rows: [[100, 1, 0], [100.25, 0, 30]] } },
  { pct: 300, minVol: 6 },
);
assert.equal(cfg[1].buy_imbalance, true);

assert.equal(lib.validateWorkspace({ name: "x", chartType: "nope" }).chartType, "candle");
assert.ok(lib.validateDrawing({ type: "hline", t0: 1, p0: 100 }));

const merged = lib.clusterBubblesHashed([
  { idx: 1, kind: "big", side: "buy", price: 100, size: 10, title: "a", lines: [] },
  { idx: 1, kind: "big", side: "buy", price: 100.1, size: 5, title: "b", lines: [] },
], 0.25);
assert.equal(merged.length, 1);
assert.equal(merged[0].size, 15);

console.log("ui-lib.cjs passed");