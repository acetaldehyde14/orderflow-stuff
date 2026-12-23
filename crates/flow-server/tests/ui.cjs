// Run from the workspace root with node crates/flow-server/tests/ui.cjs
const fs = require("node:fs");
const vm = require("node:vm");
const assert = require("node:assert/strict");
const read = name => fs.readFileSync("public/" + name, "utf8");
for (const name of ["app.js", "imprint.js", "index.html", "styles.css"]) {
  assert.equal(read(name), fs.readFileSync("crates/flow-server/static/" + name, "utf8"));
}
const app = read("app.js").split('$("symbol").onchange =')[0];
const ctx = new Proxy({ measureText: s => ({ width: String(s).length * 6 }) },
  { get: (obj, key) => obj[key] || (() => {}) });
const elements = {};
const document = {
  getElementById: id => elements[id] ??= {
    clientWidth: 1300, getContext: () => ctx, style: {}, checked: true,
    classList: { toggle() {} },
  },
};
for (const symbol of ["es", "nq"]) {
  const sample = JSON.parse(read("sample-" + symbol + ".json"));
  assert.equal(sample.mode, "historical");
  assert.equal(sample.source, "sample");
  vm.runInNewContext(read("imprint.js") + "\n" + app + "\n" + `
    const snap = sample.snapshot;
    state.symbol = snap.root;
    state.snapshot = snap;
    for (const range of Object.keys(RANGE_HOURS)) {
      const bars = filterSnapshotRange(snap, range).candles;
      assert.ok(bars.length > 100);
      assert.ok(snap.last_ts - bars[0].start_ns <= RANGE_HOURS[range] * 3600e9);
    }
    for (const type of ["off","bidask","profile","ladder","delta","volume"]) {
      imprintState.type = type;
      drawChart(snap);
    }
    imprintState.type = "off";
    $("show-big").checked = $("show-absorption").checked = false;
    drawChart(snap);
    assert.ok(!state.hits.some(h => ["big","sweep-absorb","absorb"].includes(h.kind)));
    const rows = [[100,1,0],[101,0,30]];
    const c = { footprint: { tick_size: 0.25, rows }, volume: 31 };
    const prep = () => preparedBars(snap,[c],0,0,1)[0].levels[1].buy_imbalance;
    imprintState.deltaFilter = 10;
    assert.equal(prep(), false);
    c.footprint = { ...c.footprint, rows: [[100,1,0],[100.25,0,30]] };
    assert.equal(prep(), true);
    imprintState.deltaFilter = 100;
    assert.equal(prep(), false);
    assert.equal(mergeEvents([], [{side:"buy"},{side:"sell"}], 2).length, 2);
    renderFeeds(snap);
    const expected = Math.min(20, snap.sweep_absorptions.length)
      + Math.min(20, snap.absorptions.filter(a => !a.from_sweep).length);
    assert.equal($("absorptions").innerHTML.match(/class="row"/g).length, expected);
    state.liveSnap = snap;
    releaseSnapshotMemory();
    const start = snap.candles.at(-1).start_ns;
    for (let step = 1; step <= 80; step++) {
      advanceSample(snap, step);
      const last = snap.candles.at(-1);
      assert.equal(last.cvd, snap.cvd);
      assert.equal(last.footprint.rows.reduce((n, row) => n + row[1] + row[2], 0), last.volume);
    }
    assert.ok(snap.candles.at(-1).start_ns > start);
  `, { document, window: { innerWidth: 1400 }, sample, assert });
  console.log(symbol, "passed");
}
