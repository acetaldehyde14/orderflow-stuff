/* Pure chart helpers — no DOM. Used by app.js and Node tests. */
"use strict";

const NY_SESSION_FMT = new Intl.DateTimeFormat("en-US", {
  timeZone: "America/New_York",
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
});

function isTypingTarget(el) {
  if (!el || el === document.body) return false;
  const tag = (el.tagName || "").toLowerCase();
  if (tag === "input" || tag === "textarea" || tag === "select") return true;
  if (el.isContentEditable) return true;
  return false;
}

function footprintImbalanceConfig(pct = 300, minVol = 6) {
  const ratio = Math.max(1, Number(pct) || 300) / 100;
  const min = Math.max(0, Number(minVol) || 0);
  return { ratio, minVol: min };
}

function footprintLevelsFromConfig(candle, cfg) {
  const rows = candle?.footprint?.rows?.length
    ? candle.footprint.rows.map((row) => [row[0], row[1] || 0, row[2] || 0])
    : (candle?.footprint?.levels || []).map((lvl) => [lvl.price, lvl.bid_volume || 0, lvl.ask_volume || 0]);
  const tick = candle?.footprint?.tick_size || 0.25;
  const { ratio, minVol } = footprintImbalanceConfig(cfg?.pct, cfg?.minVol);
  const byTick = new Map(rows.map((row) => [Math.round(row[0] / tick), row]));
  const mean = rows.length ? rows.reduce((sum, row) => sum + row[1] + row[2], 0) / rows.length : 0;
  return rows.map((row) => {
    const t = Math.round(row[0] / tick);
    const below = byTick.get(t - 1);
    const above = byTick.get(t + 1);
    const bid = row[1] || 0;
    const ask = row[2] || 0;
    return {
      price: row[0],
      bid_volume: bid,
      ask_volume: ask,
      delta: ask - bid,
      buy_imbalance: ask >= minVol && !!below && below[1] > 0 && ask >= ratio * below[1],
      sell_imbalance: bid >= minVol && !!above && above[2] > 0 && bid >= ratio * above[2],
      high_volume_node: mean > 0 && bid + ask >= 2 * mean,
    };
  });
}

function mergeCandleDeltaExtrema(last, candle) {
  const offset = last.delta;
  last.min_delta = Math.min(last.min_delta ?? 0, offset + (candle.min_delta ?? 0));
  last.max_delta = Math.max(last.max_delta ?? 0, offset + (candle.max_delta ?? 0));
  return last;
}

function heikinAshiCandles(candles) {
  const out = [];
  let prevHa = null;
  for (const c of candles || []) {
    const haClose = (c.open + c.high + c.low + c.close) / 4;
    const haOpen = prevHa ? (prevHa.open + prevHa.close) / 2 : (c.open + c.close) / 2;
    const haHigh = Math.max(c.high, haOpen, haClose);
    const haLow = Math.min(c.low, haOpen, haClose);
    const bar = { ...c, open: haOpen, high: haHigh, low: haLow, close: haClose };
    out.push(bar);
    prevHa = bar;
  }
  return out;
}

function transformDisplayCandles(candles, chartType) {
  const src = candles || [];
  if (chartType === "heikin") return heikinAshiCandles(src);
  return src;
}

function computeSma(candles, period) {
  const p = Math.max(1, period | 0);
  const closes = (candles || []).map((c) => c.close);
  const out = new Array(closes.length).fill(null);
  let sum = 0;
  for (let i = 0; i < closes.length; i++) {
    sum += closes[i];
    if (i >= p) sum -= closes[i - p];
    if (i >= p - 1) out[i] = sum / p;
  }
  return out;
}

function computeEma(candles, period) {
  const p = Math.max(1, period | 0);
  const closes = (candles || []).map((c) => c.close);
  const out = new Array(closes.length).fill(null);
  const k = 2 / (p + 1);
  let ema = null;
  for (let i = 0; i < closes.length; i++) {
    if (i < p - 1) continue;
    if (ema == null) {
      let sum = 0;
      for (let j = i - p + 1; j <= i; j++) sum += closes[j];
      ema = sum / p;
    } else {
      ema = closes[i] * k + ema * (1 - k);
    }
    out[i] = ema;
  }
  return out;
}

function nySessionKey(startNs) {
  const parts = NY_SESSION_FMT.formatToParts(new Date(startNs / 1e6));
  const get = (t) => parts.find((p) => p.type === t)?.value || "";
  return `${get("year")}-${get("month")}-${get("day")}`;
}

function computeSessionVwap(candles) {
  const n = (candles || []).length;
  const vwap = new Array(n).fill(null);
  const upper1 = new Array(n).fill(null);
  const lower1 = new Array(n).fill(null);
  const upper2 = new Array(n).fill(null);
  const lower2 = new Array(n).fill(null);
  let session = null;
  let sumPv = 0;
  let sumV = 0;
  let sumTp2V = 0;
  for (let i = 0; i < n; i++) {
    const c = candles[i];
    const key = nySessionKey(c.start_ns);
    if (key !== session) {
      session = key;
      sumPv = 0;
      sumV = 0;
      sumTp2V = 0;
    }
    const tp = (c.high + c.low + c.close) / 3;
    const vol = Math.max(0, c.volume || 0);
    sumPv += tp * vol;
    sumTp2V += tp * tp * vol;
    sumV += vol;
    if (sumV > 0) {
      const mean = sumPv / sumV;
      const variance = Math.max(0, sumTp2V / sumV - mean * mean);
      const stdev = Math.sqrt(variance);
      vwap[i] = mean;
      upper1[i] = mean + stdev;
      lower1[i] = mean - stdev;
      upper2[i] = mean + 2 * stdev;
      lower2[i] = mean - 2 * stdev;
    }
  }
  return { vwap, upper1, lower1, upper2, lower2 };
}

function rangeWindowMeta(candles, lastTs, hours, limit) {
  const startNs = lastTs - hours * 3600e9;
  let first = Math.max(0, (candles || []).length - limit);
  while (first < (candles || []).length && candles[first].start_ns < startNs) first++;
  return { startNs, first };
}

function filterEventsInRange(arr, startNs, key = "ts_event") {
  const src = arr || [];
  if (!src.length) return src;
  return src.filter((e) => (e[key] ?? e.ts_event) >= startNs);
}

function buildRangedSnapshotView(snap, startNs, first) {
  const candles = snap.candles || [];
  const next = { ...snap, candles: first ? candles.slice(first) : candles };
  const keep = (ts) => ts >= startNs;
  next.sweeps = filterEventsInRange(snap.sweeps, startNs);
  next.absorptions = filterEventsInRange(snap.absorptions, startNs);
  next.sweep_absorptions = (snap.sweep_absorptions || []).filter(
    (e) => e.zone_end_ns == null || keep(e.zone_end_ns) || keep(e.ts_event),
  );
  next.confluence = filterEventsInRange(snap.confluence, startNs);
  next.big_trades = filterEventsInRange(snap.big_trades, startNs);
  const tape = snap.options_flow || [];
  next.options_flow = tape.some((e) => !keep(e.ts_event)) ? tape.filter((e) => keep(e.ts_event)) : tape;
  return next;
}

function trimSnapshotIncremental(snap, range, hours, limit, prev) {
  if (!snap) return null;
  const candles = snap.candles || [];
  if (!candles.length) return { snap, startNs: 0, first: 0, view: snap, hours, limit, candleLen: 0, range };
  const last = snap.last_ts || candles.at(-1).start_ns;
  const meta = rangeWindowMeta(candles, last, hours, limit);
  const candleLen = candles.length;
  if (
    prev && prev.snap === snap && prev.range === range && prev.startNs === meta.startNs
    && prev.first === meta.first && prev.candleLen === candleLen
  ) {
    return prev;
  }
  if (
    prev && prev.snap === snap && prev.range === range && prev.startNs === meta.startNs
    && prev.first === meta.first && prev.candleLen < candleLen && prev.view
  ) {
    const view = buildRangedSnapshotView(snap, meta.startNs, meta.first);
    return { snap, startNs: meta.startNs, first: meta.first, view, hours, limit, candleLen, range };
  }
  const view = buildRangedSnapshotView(snap, meta.startNs, meta.first);
  return { snap, startNs: meta.startNs, first: meta.first, view, hours, limit, candleLen, range };
}

function trimArrHeadInPlace(arr, startNs, key = "ts_event") {
  if (!arr?.length) return 0;
  let i = 0;
  while (i < arr.length && (arr[i][key] ?? 0) < startNs) i++;
  if (i > 0) arr.splice(0, i);
  return i;
}

function trimBaseSnapshotToRange(snap, hours, limit) {
  if (!snap?.candles?.length) return null;
  const candles = snap.candles;
  const last = snap.last_ts || candles.at(-1).start_ns;
  const { startNs, first } = rangeWindowMeta(candles, last, hours, limit);
  if (first > 0) snap.candles = candles.slice(first);
  trimArrHeadInPlace(snap.sweeps, startNs);
  trimArrHeadInPlace(snap.absorptions, startNs);
  trimArrHeadInPlace(snap.big_trades, startNs);
  trimArrHeadInPlace(snap.confluence, startNs);
  trimArrHeadInPlace(snap.options_flow, startNs);
  if (snap.sweep_absorptions?.length) {
    snap.sweep_absorptions = snap.sweep_absorptions.filter(
      (e) => e.zone_end_ns == null || e.zone_end_ns >= startNs || e.ts_event >= startNs,
    );
  }
  if (snap.candles.length > 45000) snap.candles.splice(0, snap.candles.length - 45000);
  return { startNs, first: 0 };
}

function candleIndexForTs(candles, ts, barNs) {
  if (!candles?.length) return 0;
  let lo = 0;
  let hi = candles.length - 1;
  let idx = 0;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (candles[mid].start_ns <= ts) {
      idx = mid;
      lo = mid + 1;
    } else hi = mid - 1;
  }
  return idx;
}

function tsFromGeomX(geom, mx) {
  const { candles, start, slot, left, barNs } = geom;
  const frac = (mx - left) / slot + start - 0.5;
  const idx = Math.max(0, Math.min(candles.length - 1, Math.floor(frac)));
  const local = frac - idx;
  return candles[idx].start_ns + local * barNs;
}

function xFromGeomTs(geom, ts) {
  const { candles, start, slot, left, barNs } = geom;
  const idx = candleIndexForTs(candles, ts, barNs);
  const frac = (ts - candles[idx].start_ns) / barNs;
  return left + (idx - start + frac + 0.5) * slot;
}

function clusterBubblesHashed(items, tick) {
  const merged = [];
  const keyMap = new Map();
  const sorted = (items || []).slice().sort((a, b) => a.idx - b.idx || a.price - b.price);
  for (const item of sorted) {
    const bucket = Math.round(item.price / (tick * 2));
    const key = `${item.idx}|${item.kind}|${item.side}|${bucket}`;
    const hit = keyMap.get(key);
    if (hit && Math.abs(hit.price - item.price) <= tick * 2 && hit.kind === item.kind) {
      const total = hit.size + item.size;
      hit.price = (hit.price * hit.size + item.price * item.size) / Math.max(1, total);
      hit.size = total;
      hit.ring = hit.ring || item.ring;
      hit.lines = hit.lines.concat(item.lines || []);
      hit.title = `${hit.title} + ${item.title}`;
    } else {
      const copy = { ...item, lines: [...(item.lines || [])] };
      merged.push(copy);
      keyMap.set(key, copy);
    }
  }
  const placed = new Map();
  merged.forEach((item) => {
    const k = `${item.idx}|${Math.round(item.price / (tick * 3))}`;
    if (placed.has(k)) {
      const prev = placed.get(k);
      item.xOff = item.side === "buy" ? -4 : 4;
      prev.xOff = prev.side === "buy" ? -4 : 4;
    }
    placed.set(k, item);
  });
  return merged;
}

function indexEventsByCandle(candles, events, tsKey, barNs = 15e9) {
  const map = new Map();
  if (!candles?.length) return map;
  const bucketNs = Math.max(1, barNs);
  for (const ev of events || []) {
    const ts = ev[tsKey];
    if (ts == null) continue;
    const idx = candleIndexForTs(candles, ts, bucketNs);
    const start = candles[idx].start_ns;
    if (ts > start + bucketNs * 2) continue;
    if (!map.has(idx)) map.set(idx, []);
    map.get(idx).push(ev);
  }
  return map;
}

function validateWorkspace(raw) {
  if (!raw || typeof raw !== "object") return null;
  const chartType = ["candle", "ohlc", "line", "heikin"].includes(raw.chartType) ? raw.chartType : "candle";
  const indicators = {
    sma20: !!raw.indicators?.sma20,
    ema50: !!raw.indicators?.ema50,
    vwap: !!raw.indicators?.vwap,
    volPane: !!raw.indicators?.volPane,
  };
  const layers = {};
  if (raw.layers && typeof raw.layers === "object") {
    for (const [k, v] of Object.entries(raw.layers)) layers[k] = !!v;
  }
  const drawings = Array.isArray(raw.drawings)
    ? raw.drawings.map(validateDrawing).filter(Boolean)
    : undefined;
  return {
    name: String(raw.name || "Workspace").slice(0, 40),
    chartType,
    indicators,
    layers,
    drawings,
    barSecs: Number(raw.barSecs) || 15,
    range: String(raw.range || "1d"),
    imprintType: String(raw.imprintType || "off"),
  };
}

function validateDrawing(raw) {
  if (!raw || typeof raw !== "object") return null;
  const types = ["hline", "trend", "rect", "fib", "measure"];
  if (!types.includes(raw.type)) return null;
  if (!Number.isFinite(raw.t0) || !Number.isFinite(raw.p0)) return null;
  return {
    id: String(raw.id || `d${Date.now()}`),
    type: raw.type,
    t0: raw.t0,
    p0: raw.p0,
    t1: Number.isFinite(raw.t1) ? raw.t1 : raw.t0,
    p1: Number.isFinite(raw.p1) ? raw.p1 : raw.p0,
    color: String(raw.color || "#5aa7ff").slice(0, 16),
  };
}

function validateAlert(raw) {
  if (!raw || typeof raw !== "object") return null;
  const types = ["price_above", "price_below", "big", "sweep"];
  if (!types.includes(raw.type)) return null;
  return {
    id: String(raw.id || `a${Date.now()}`),
    symbol: String(raw.symbol || "NQ").slice(0, 8),
    type: raw.type,
    level: Number.isFinite(raw.level) ? raw.level : null,
    minSize: Number.isFinite(raw.minSize) ? raw.minSize : 40,
    since: Number.isFinite(raw.since) ? raw.since : 0,
    fired: !!raw.fired,
  };
}

if (typeof module !== "undefined") {
  module.exports = {
    isTypingTarget,
    footprintImbalanceConfig,
    footprintLevelsFromConfig,
    mergeCandleDeltaExtrema,
    heikinAshiCandles,
    transformDisplayCandles,
    computeSma,
    computeEma,
    computeSessionVwap,
    nySessionKey,
    rangeWindowMeta,
    filterEventsInRange,
    buildRangedSnapshotView,
    trimSnapshotIncremental,
    trimBaseSnapshotToRange,
    candleIndexForTs,
    tsFromGeomX,
    xFromGeomTs,
    clusterBubblesHashed,
    indexEventsByCandle,
    validateWorkspace,
    validateDrawing,
    validateAlert,
  };
}