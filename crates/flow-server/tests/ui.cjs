// Run from the workspace root with node crates/flow-server/tests/ui.cjs
const fs = require("node:fs");
const vm = require("node:vm");
const assert = require("node:assert/strict");
const read = name => fs.readFileSync("public/" + name, "utf8");
for (const name of ["app.js", "imprint.js", "index.html", "styles.css", "chart-lib.js", "chart-features.js"]) {
  assert.equal(read(name), fs.readFileSync("crates/flow-server/static/" + name, "utf8"));
}
const prelude = read("chart-lib.js") + "\n" + read("chart-features.js") + "\n";
const app = prelude + read("app.js").split('$("symbol").onchange =')[0];
const ctx = new Proxy({ measureText: s => ({ width: String(s).length * 6 }) },
  { get: (obj, key) => obj[key] || (() => {}) });
const elements = {};
function makeEl(tag) {
  const kids = [];
  return {
    tagName: String(tag).toUpperCase(),
    className: "",
    style: {},
    checked: true,
    dataset: {},
    setAttribute() {},
    clientWidth: tag === "canvas" ? 1300 : 0,
    children: kids,
    childNodes: kids,
    textContent: "",
    innerHTML: "",
    classList: { toggle() {}, add() {}, remove() {} },
    appendChild(c) { kids.push(c); return c; },
    append(...nodes) { nodes.forEach((n) => kids.push(n)); },
    replaceChildren(...nodes) { kids.length = 0; nodes.forEach((n) => kids.push(n)); },
    getContext: () => ctx,
    parentElement: { querySelector: () => ({ style: { display: "" } }) },
  };
}
const document = {
  getElementById: id => elements[id] ??= makeEl("div"),
  createElement: (tag) => makeEl(tag),
  createTextNode: (t) => ({ textContent: t, nodeType: 3 }),
  body: makeEl("body"),
  activeElement: null,
  hidden: false,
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
      assert.ok(snap.last_ts - bars[0].start_ns <= RANGE_HOURS[range] * 3600e9 + 15e9);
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
    const evBase = [{side:"buy"}];
    const mergedEvents = mergeEvents(evBase, [{side:"sell"}], 5);
    assert.equal(mergedEvents, evBase, "live event updates reuse the retained array");
    assert.equal(evBase.length, 2);
    assert.equal(mergeEvents(evBase, [], 5), evBase);
    state.dataRevision = 5;
    bumpDataRevision();
    assert.equal(state.dataRevision, 6);
    renderFeeds(snap);
    renderOptions({ ...snap, options_flow: [] });
    assert.equal($("options-tape").children[0].textContent, "No option prints");
    const expected = Math.min(20, snap.sweep_absorptions.length)
      + Math.min(20, snap.absorptions.filter(a => !a.from_sweep).length);
    assert.equal($("absorptions").children.length, expected);
    const live = JSON.parse(JSON.stringify(snap));
    state.staticMode = false;
    state.range = "7d";
    state.barSecs = 60;
    state.nativeBarSecs = 15;
    state.baseSnapshot = live;
    const initial = viewSnapshot();
    const firstAggregated = initial.candles[0];
    const tail = JSON.parse(JSON.stringify(live.candles.at(-1)));
    tail.close += 0.25;
    tail.high = Math.max(tail.high, tail.close);
    state.wsSeq = 0;
    applySnapshot = () => {};
    applyDelta({ seq: 1, symbol: live.root, generation: state.generation, mode: "live",
      last_ts: live.last_ts, last_price: tail.close, candles: [tail] });
    bumpDataRevision();
    const updated = viewSnapshot();
    assert.equal(updated.candles[0], firstAggregated, "live updates reuse completed aggregated candles");
    assert.equal(updated.candles.at(-1).close, tail.close);
    assert.equal(mergeEvents([{ side: "buy" }], [], 0).length, 0);
    $("ind-sma").checked = $("ind-ema").checked = $("ind-vwap").checked = true;
    bumpDataRevision();
    const beforeIndicators = indicatorBundle(updated.candles);
    const beforeHa = displayCandlesCached(updated.candles, "heikin");
    const nextTail = JSON.parse(JSON.stringify(tail));
    nextTail.close -= 0.5;
    nextTail.low = Math.min(nextTail.low, nextTail.close);
    nextTail.volume += 3;
    let captured;
    applySnapshot = (s, note, opts) => { captured = opts; };
    applyDelta({ seq: 2, symbol: live.root, generation: state.generation, mode: "live",
      last_ts: live.last_ts, last_price: nextTail.close, candles: [nextTail] });
    bumpDataRevision(captured.changedFrom);
    const nextView = viewSnapshot();
    const afterIndicators = indicatorBundle(nextView.candles);
    assert.equal(afterIndicators.vwap, beforeIndicators.vwap, "live indicators reuse previous series");
    const plain = v => JSON.parse(JSON.stringify(v));
    assert.deepEqual(plain(afterIndicators.sma20), plain(computeSma(nextView.candles, 20)));
    assert.deepEqual(plain(afterIndicators.ema50), plain(computeEma(nextView.candles, 50)));
    assert.deepEqual(plain(afterIndicators.vwap), plain(computeSessionVwap(nextView.candles)));
    const afterHa = displayCandlesCached(nextView.candles, "heikin");
    assert.equal(afterHa, beforeHa);
    assert.deepEqual(plain(afterHa), plain(heikinAshiCandles(nextView.candles)));
    $("ind-sma").checked = $("ind-ema").checked = $("ind-vwap").checked = false;
    state.barSecs = 15;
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
    const full = JSON.parse(JSON.stringify(sample.snapshot));
    const kept = full.candles.length;
    state.range = "1h";
    const narrowed = filterSnapshotRange(full, "1h").candles.length;
    state.range = "7d";
    const expanded = filterSnapshotRange(full, "7d").candles.length;
    assert.ok(narrowed < expanded, "expanding the range recovers candles from the retained tape");
    assert.equal(full.candles.length, kept);
    const notes = [];
    pushNotification = (text) => notes.push(text);
    chartFeat.alerts = [{
      id: "same-ts", symbol: snap.root, type: "big", minSize: 40, fired: false,
      sweepOffset: 0, bigOffset: 1, since: 5,
    }];
    chartFeat.otherAlerts = [];
    state.mode = "live";
    state.baseSnapshot = {
      root: snap.root,
      offsets: [0, 0, 3, 0],
      sweeps: [],
      big_trades: [
        { ts_event: 5, price: 1, size: 10 },
        { ts_event: 5, price: 1, size: 50 },
        { ts_event: 5, price: 1, size: 12 },
      ],
    };
    evaluateAlerts(state.baseSnapshot, snap.root);
    assert.equal(chartFeat.alerts[0].fired, true, "same-timestamp big trade fires");
    assert.match(notes.join(" "), /big trade 50/);
  `, { document, window: { innerWidth: 1400 }, sample, assert });
  console.log(symbol, "passed");
}

// Exercise asynchronous state changes without a backend or a real-time feed.
process.env.TZ = "Asia/Singapore";
document.querySelectorAll = () => [];
vm.runInNewContext(read("imprint.js") + "\n" + app + "\n" + `
  (async () => {
    const ts = Date.parse("2026-12-16T15:15:00Z") * 1e6;
    const session = nySessionKey(ts);
    state.displayTz = "local";
    assert.match(fmtTs(ts), /^23:15:00 /);
    assert.equal(nySessionKey(ts), session);
    const tape = document.createElement("div");
    renderStaticOrderflowFallback(tape, { big_trades: [{ ts_event: ts, price: 1 }] });
    assert.ok(tape.children[1].children[0].textContent.startsWith(fmtTs(ts)));
    state.displayTz = "et";
    assert.match(fmtTs(ts), /^10:15:00 EST$/);

    const handlers = {};
    const input = { addEventListener: (event, fn) => { handlers[event] = fn; } };
    for (const [first, second] of [["12h", "36h"], ["45s", "2m"]]) {
      const seen = [];
      bindCustomInput(input, (value) => seen.push(value));
      input.value = first;
      handlers.keydown({ key: "Enter" });
      handlers.change();
      input.value = second;
      handlers.change();
      input.value = first;
      handlers.change();
      assert.deepEqual(seen, [first, second, first]);
    }

    let tick;
    globalThis.setInterval = (fn) => { tick = fn; return 1; };
    globalThis.clearInterval = () => {};
    state.staticMode = true;
    state.bases.NQ = sample;
    const original = sample.snapshot.last_ts;
    await setMode("live");
    tick();
    assert.ok(state.snapshot.last_ts > original);
    await setMode("historical");
    assert.equal(state.snapshot.last_ts, original);
    await setMode("live");
    tick();
    assert.ok(state.snapshot.last_ts > original);
    assert.equal(sample.snapshot.last_ts, original);

    state.staticMode = false;
    state.mode = "historical";
    globalThis.fetch = async (_, { signal }) => ({
      ok: true,
      json: () => new Promise((resolve, reject) => {
        signal.addEventListener("abort", () => reject(signal.reason));
      }),
    });
    await assert.rejects(readJson("stalled", { timeoutMs: 10 }), /timed out/);
    const good = state.baseSnapshot;
    const urls = [];
    globalThis.fetch = async url => {
      urls.push(url);
      if (urls.length === 1) return { ok: true, json: async () => ({
        loading: true, mode: "historical", native_bar_secs: 15,
        snapshot: { ...good, candles: good.candles.slice(-20) },
      }) };
      return { ok: false, status: 502, json: async () => ({ error: "history unavailable" }) };
    };
    await loadHistory("7d");
    assert.equal(state.range, "1h");
    assert.equal(state.baseSnapshot, good);
    assert.ok(state.snapshot.candles.length > 20);
    assert.match($("banner").textContent, /history unavailable/);
    assert.equal(urls.length, 2);
    assert.match(urls[0], /retry=true/);
    assert.doesNotMatch(urls[1], /retry=true/);

    state.mode = "live";
    nextPollAt = 0;
    globalThis.WebSocket = class { readyState = 1; send() {} };
    globalThis.setTimeout = () => {};
    let polls = 0;
    readJson = async () => { polls++; return {}; };
    connectWs();
    liveSocket.onopen();
    await loadHistory("1h", false, true);
    assert.equal(polls, 0);
    wsResyncUntil = Date.now() - 1;
    await loadHistory("1h", false, true);
    assert.equal(polls, 1);
    requestStream();
    liveSocket.onclose();
    await loadHistory("1h", false, true);
    assert.equal(polls, 2);
  })()
`, {
  document, window: {}, location: { protocol: "http:", host: "localhost" },
  sample: JSON.parse(read("sample-nq.json")), assert, setTimeout, clearTimeout,
  AbortController, structuredClone,
}).then(() => console.log("UI state transitions passed")).catch(err => {
  console.error(err);
  process.exitCode = 1;
});
