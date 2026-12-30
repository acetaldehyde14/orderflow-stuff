/* Pure chart helpers — no DOM. Used by app.js and Node tests. */
"use strict";

const NY_SESSION_FMT = new Intl.DateTimeFormat("en-US", {
  timeZone: "America/New_York",
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  hourCycle: "h23",
});

// CME futures sessions begin at 18:00 New York time.
function nySessionKey(startNs) {
  const parts = NY_SESSION_FMT.formatToParts(new Date(startNs / 1e6));
  const get = (t) => parts.find((p) => p.type === t)?.value || "";
  const date = new Date(Date.UTC(Number(get("year")), Number(get("month")) - 1, Number(get("day"))));
  if (Number(get("hour")) >= 18) date.setUTCDate(date.getUTCDate() + 1);
  while (date.getUTCDay() === 0 || date.getUTCDay() === 6) {
    date.setUTCDate(date.getUTCDate() + 1);
  }
  return date.toISOString().slice(0, 10);
}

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

function heikinAshiCandles(candles, ctx = null) {
  const src = candles || [];
  const out = ctx?.resume ? ctx.previous : [];
  const start = ctx?.resume ? ctx.index : 0;
  out.length = start;
  let prevHa = start > 0 ? out[start - 1] : null;
  for (let i = start; i < src.length; i++) {
    const c = src[i];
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

function transformDisplayCandles(candles, chartType, ctx = null) {
  const src = candles || [];
  if (chartType === "heikin") return heikinAshiCandles(src, ctx);
  return src;
}

function computeSma(candles, period, ctx = null) {
  const p = Math.max(1, period | 0);
  const n = (candles || []).length;
  const out = ctx?.resume ? ctx.previous.sma20 : new Array(n).fill(null);
  let sum = ctx?.resume ? ctx.saved.sma20 : 0;
  for (let i = ctx?.resume ? ctx.index : 0; i < n; i++) {
    if (ctx && i === ctx.saveAt) ctx.savedNext.sma20 = sum;
    sum += candles[i].close;
    if (i >= p) sum -= candles[i - p].close;
    if (i >= p - 1) out[i] = sum / p;
  }
  return out;
}

function computeEma(candles, period, ctx = null) {
  const p = Math.max(1, period | 0);
  const n = (candles || []).length;
  const out = ctx?.resume ? ctx.previous.ema50 : new Array(n).fill(null);
  const k = 2 / (p + 1);
  let ema = ctx?.resume ? ctx.saved.ema50 : null;
  for (let i = ctx?.resume ? ctx.index : 0; i < n; i++) {
    if (ctx && i === ctx.saveAt) ctx.savedNext.ema50 = ema;
    if (i < p - 1) continue;
    const close = candles[i].close;
    if (ema == null) {
      let sum = 0;
      for (let j = i - p + 1; j <= i; j++) sum += candles[j].close;
      ema = sum / p;
    } else {
      ema = close * k + ema * (1 - k);
    }
    out[i] = ema;
  }
  return out;
}

function computeSessionVwap(candles, ctx = null) {
  const n = (candles || []).length;
  const prev = ctx?.resume ? ctx.previous.vwap : null;
  const result = prev || {
    vwap: new Array(n).fill(null),
    upper1: new Array(n).fill(null),
    lower1: new Array(n).fill(null),
    upper2: new Array(n).fill(null),
    lower2: new Array(n).fill(null),
  };
  const { vwap, upper1, lower1, upper2, lower2 } = result;
  let session = null;
  let hour = null;
  let mean = 0;
  let sumV = 0;
  let m2 = 0;
  if (prev) ({ session, hour, mean, sumV, m2 } = ctx.saved.vwap);
  for (let i = ctx?.resume ? ctx.index : 0; i < n; i++) {
    if (ctx && i === ctx.saveAt) ctx.savedNext.vwap = { session, hour, mean, sumV, m2 };
    const c = candles[i];
    vwap[i] = upper1[i] = lower1[i] = upper2[i] = lower2[i] = null;
    // New York session boundaries fall on whole UTC hours.
    const h = Math.floor(c.start_ns / 3_600_000_000_000);
    if (h !== hour) {
      hour = h;
      const key = nySessionKey(c.start_ns);
      if (key !== session) {
        session = key;
        mean = 0;
        sumV = 0;
        m2 = 0;
      }
    }
    const tp = (c.high + c.low + c.close) / 3;
    const vol = Math.max(0, c.volume || 0);
    if (vol > 0) {
      const delta = tp - mean;
      sumV += vol;
      mean += delta * vol / sumV;
      m2 += vol * delta * (tp - mean);
    }
    if (sumV > 0) {
      const stdev = Math.sqrt(Math.max(0, m2 / sumV));
      vwap[i] = mean;
      upper1[i] = mean + stdev;
      lower1[i] = mean - stdev;
      upper2[i] = mean + 2 * stdev;
      lower2[i] = mean - 2 * stdev;
    }
  }
  return result;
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

function normalizeBarSecs(value) {
  const n = Number(value);
  if (!Number.isFinite(n) || n <= 0) return 15;
  return Math.max(1, Math.round(n));
}

function normalizeRange(value) {
  const raw = String(value || "1h").trim().toLowerCase();
  const match = raw.match(/^(\d+)(h|d)$/);
  if (!match) return "1h";
  const hours = Number(match[1]) * (match[2] === "d" ? 24 : 1);
  if (hours % 24 === 0 && hours >= 24) return `${hours / 24}d`;
  return `${Math.max(1, hours)}h`;
}

function validateWorkspace(raw) {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const chartType = ["candle", "ohlc", "line", "heikin"].includes(raw.chartType) ? raw.chartType : "candle";
  const indicators = {
    sma20: !!raw.indicators?.sma20,
    ema50: !!raw.indicators?.ema50,
    vwap: !!raw.indicators?.vwap,
    volPane: !!raw.indicators?.volPane,
  };
  const layers = {};
  if (raw.layers && typeof raw.layers === "object" && !Array.isArray(raw.layers)) {
    for (const [k, v] of Object.entries(raw.layers)) layers[k] = !!v;
  }
  const drawings = Array.isArray(raw.drawings)
    ? raw.drawings.map(validateDrawing).filter(Boolean)
    : [];
  return {
    name: String(raw.name || "Workspace").slice(0, 40),
    symbol: String(raw.symbol || "NQ").slice(0, 8),
    chartType,
    indicators,
    layers,
    drawings,
    barSecs: normalizeBarSecs(raw.barSecs),
    range: normalizeRange(raw.range),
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
  const needsLevel = raw.type === "price_above" || raw.type === "price_below";
  if (needsLevel && !Number.isFinite(raw.level)) return null;
  return {
    id: String(raw.id || `a${Date.now()}`),
    symbol: String(raw.symbol || "NQ").slice(0, 8),
    type: raw.type,
    level: Number.isFinite(raw.level) ? raw.level : null,
    minSize: Number.isFinite(raw.minSize) ? raw.minSize : 40,
    since: Number.isFinite(raw.since) ? raw.since : 0,
    sweepOffset: Number.isFinite(raw.sweepOffset) ? raw.sweepOffset : null,
    bigOffset: Number.isFinite(raw.bigOffset) ? raw.bigOffset : null,
    fired: !!raw.fired,
  };
}

function candleSeriesFingerprint(candles) {
  const last = candles?.at(-1);
  if (!last) return "0";
  return `${candles.length}:${last.start_ns}:${last.close}:${last.volume}:${last.high}:${last.low}`;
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
    candleIndexForTs,
    tsFromGeomX,
    xFromGeomTs,
    validateWorkspace,
    validateDrawing,
    validateAlert,
    candleSeriesFingerprint,
  };
}