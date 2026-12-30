const MIN_VISIBLE_BARS = 12;
const DEFAULT_VISIBLE_BARS = 80;
const BASE_BAR_SECS = 15;
const NY_TZ = "America/New_York";
const RANGE_CANDLES = { "1h": 400, "6h": 2000, "1d": 8000, "3d": 24000, "7d": 45000 };
const RANGE_HOURS = { "1h": 1, "6h": 6, "1d": 24, "3d": 72, "7d": 168 };
let pollInFlight = false;
let modePending = false;
let aggregateCache = null;
const IDB_NAME = "flowline-snapshots";
const IDB_STORE = "snapshots";
const BAR_PRESETS = [15, 30, 60, 300, 900];

const state = {
  symbol: "NQ",
  mode: "live",
  range: "1h",
  barSecs: 15,
  nativeBarSecs: 15,
  baseSnapshot: null,
  snapshot: null,
  source: "sample",
  staticMode: false,
  loading: false,
  historyLoadInFlight: false,
  historyFailed: false,
  historyError: null,
  cacheEnabled: true,
  cacheHit: false,
  progress: null,
  bases: {},
  liveSnap: null,
  liveStep: 0,
  hits: [],
  hoverStrike: null,
  chartGeom: null,
  view: defaultView(),
  scrollLock: false,
  invertScroll: false,
  headerCollapsed: false,
  headerReclaimPx: 0,
  headerExpandedPx: 0,
  generation: 0,
  streamReady: false,
  wsSeq: 0,
  wsOpen: false,
  displayTz: "et",
  liveFeed: "idle",
  liveError: null,
  lastLiveAgeMs: null,
  dataRevision: 0,
};

const $ = (id) => document.getElementById(id);
let staticLiveTimer = null;
let snapshotSeq = 0;
let drawQueued = false;
let crosshairQueued = false;
let lastPanelMs = 0;
let liveSocket = null;
let drawPendingWhileHidden = false;
const raf = typeof requestAnimationFrame === "function"
  ? requestAnimationFrame.bind(globalThis)
  : (fn) => { fn(); };

function candleNs() {
  return (state.barSecs || BASE_BAR_SECS) * 1e9;
}

function parseBarSecs(value) {
  const raw = String(value || "").trim().toLowerCase();
  if (!raw) return null;
  let secs = NaN;
  if (raw.endsWith("h")) secs = Number(raw.slice(0, -1)) * 3600;
  else if (raw.endsWith("m")) secs = Number(raw.slice(0, -1)) * 60;
  else if (raw.endsWith("s")) secs = Number(raw.slice(0, -1));
  else secs = Number(raw);
  if (!Number.isFinite(secs) || secs < 1) return null;
  return Math.min(3600, Math.round(secs));
}

function parseLookbackHours(value) {
  const raw = String(value || "").trim().toLowerCase();
  if (!raw) return null;
  let hours = NaN;
  if (raw.endsWith("d")) hours = Number(raw.slice(0, -1)) * 24;
  else if (raw.endsWith("h")) hours = Number(raw.slice(0, -1));
  else if (raw.endsWith("m")) hours = Math.ceil(Number(raw.slice(0, -1)) / 60);
  else if (RANGE_HOURS[raw]) hours = RANGE_HOURS[raw];
  else hours = Number(raw) * 24;
  if (!Number.isFinite(hours) || hours <= 0) return null;
  return Math.max(1, Math.min(168, Math.round(hours)));
}

function lookbackLabel(hours) {
  const h = Math.max(1, Math.min(168, Math.round(hours)));
  return h % 24 === 0 ? `${h / 24}d` : `${h}h`;
}

function nativeBarSecs(barSecs = state.barSecs) {
  const bar = barSecs || BASE_BAR_SECS;
  if (bar >= BASE_BAR_SECS && bar % BASE_BAR_SECS === 0) return BASE_BAR_SECS;
  return bar;
}

function barLabel(secs = state.barSecs) {
  if (secs % 3600 === 0) return `${secs / 3600}h`;
  if (secs % 60 === 0) return `${secs / 60}m`;
  return `${secs}s`;
}

function persistPrefs() {
  try {
    localStorage.setItem("flowline.range", state.range);
    localStorage.setItem("flowline.barSecs", String(state.barSecs));
  } catch {}
}

function loadPrefs() {
  try {
    const range = localStorage.getItem("flowline.range");
    const hours = parseLookbackHours(range);
    if (hours) state.range = lookbackLabel(hours);
    const bar = parseBarSecs(localStorage.getItem("flowline.barSecs"));
    if (bar) state.barSecs = bar;
    if (localStorage.getItem("flowline.displayTz") === "local") state.displayTz = "local";
  } catch {}
}

function footprintRows(candle) {
  const fp = candle?.footprint || {};
  if (Array.isArray(fp.rows) && fp.rows.length) return fp.rows.map((row) => [row[0], row[1] || 0, row[2] || 0]);
  return (fp.levels || []).map((lvl) => [lvl.price, lvl.bid_volume || 0, lvl.ask_volume || 0]);
}

function footprintLevelsFromRows(candle) {
  const pct = typeof imprintState !== "undefined" ? imprintState.imbalancePct : 300;
  const stub = { footprint: { tick_size: candle?.footprint?.tick_size || 0.25, rows: footprintRows(candle) } };
  return footprintLevelsFromConfig(stub, { pct, minVol: 6 });
}

function openSnapshotDb() {
  return new Promise((resolve, reject) => {
    if (!window.indexedDB) {
      resolve(null);
      return;
    }
    const req = indexedDB.open(IDB_NAME, 1);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(IDB_STORE)) db.createObjectStore(IDB_STORE);
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

async function clearCachedSnapshots() {
  try {
    const db = await openSnapshotDb();
    if (!db) return;
    await new Promise((resolve) => {
      const tx = db.transaction(IDB_STORE, "readwrite");
      tx.objectStore(IDB_STORE).clear();
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
    });
  } catch {}
}

function mergeFootprint(into, next) {
  const map = new Map();
  for (const row of footprintRows(into).concat(footprintRows(next))) {
    const key = Math.round(row[0] / (into.footprint?.tick_size || 0.25));
    const prev = map.get(key) || [row[0], 0, 0];
    prev[1] += row[1] || 0;
    prev[2] += row[2] || 0;
    map.set(key, prev);
  }
  const rows = [...map.values()].sort((a, b) => a[0] - b[0]);
  into.footprint = into.footprint || {};
  into.footprint.rows = rows;
  delete into.footprint.levels;
}

function finishFootprint(candle) {
  const fp = candle.footprint;
  const levels = footprintLevelsFromRows(candle);
  const va = valueAreaRange(levels, 0.70);
  const stacks = buy => stackedZones(levels, buy, fp.tick_size || 0.25, 3).map(z => [z.lo, z.hi]);
  const twoSided = l => !!l && l.bid_volume > 0 && l.ask_volume > 0;
  Object.assign(fp, {
    levels, poc: va?.pocPrice ?? null, vah: va?.vahPrice ?? null, val: va?.valPrice ?? null,
    stacked_buy: stacks(true), stacked_sell: stacks(false),
    unfinished_low: twoSided(levels[0]), unfinished_high: twoSided(levels.at(-1)),
  });
}

function aggregateCandles(candles, barSecs, nativeSecs) {
  if (!candles?.length) return [];
  if (!barSecs || barSecs === nativeSecs || barSecs < nativeSecs) return candles;
  const barNs = barSecs * 1e9;
  const out = [];
  for (const candle of candles) {
    const start = Math.floor(candle.start_ns / barNs) * barNs;
    const last = out[out.length - 1];
    if (last && last.start_ns === start) {
      const offset = last.delta;
      last.high = Math.max(last.high, candle.high);
      last.low = Math.min(last.low, candle.low);
      last.close = candle.close;
      last.volume += candle.volume;
      last.buy_volume += candle.buy_volume;
      last.sell_volume += candle.sell_volume;
      last.delta = last.buy_volume - last.sell_volume;
      last.trade_count += candle.trade_count;
      last.cvd = candle.cvd;
      last.min_delta = Math.min(last.min_delta ?? 0, offset + (candle.min_delta ?? 0));
      last.max_delta = Math.max(last.max_delta ?? 0, offset + (candle.max_delta ?? 0));
      mergeFootprint(last, candle);
      continue;
    }
    const next = {
      ...candle,
      start_ns: start,
      footprint: candle.footprint ? { ...candle.footprint } : { levels: [], rows: [] },
    };
    if (candle.footprint?.levels) next.footprint.levels = candle.footprint.levels.map((lvl) => ({ ...lvl }));
    if (candle.footprint?.rows) next.footprint.rows = candle.footprint.rows.map((row) => row.slice());
    out.push(next);
  }
  for (const bar of out) finishFootprint(bar);
  return out;
}

function viewSnapshot(filtered = null) {
  const base = state.baseSnapshot;
  if (!base) return base;
  const ranged = filtered || filterSnapshotRange(base);
  const native = state.nativeBarSecs || BASE_BAR_SECS;
  if ((state.barSecs || native) === native) return ranged;
  const bars = ranged.candles || [];
  if (!bars.length) return ranged;
  const width = state.barSecs * 1e9;
  const bucket = (c) => Math.floor(c.start_ns / width) * width;
  let candles;
  const stable = state.baseSnapshot;
  const pct = typeof imprintState !== "undefined" ? imprintState.imbalancePct : 300;
  if (aggregateCache?.width === width && aggregateCache.base === stable && bars.length > 4 &&
      aggregateCache.native === native && aggregateCache.pct === pct && aggregateCache.last <= bars.at(-1).start_ns &&
      aggregateCache.first === bars[0]) {
    const from = bucket(bars.at(-4));
    let i = bars.length - 4;
    while (i && bars[i - 1].start_ns >= from) i--;
    candles = aggregateCache.candles.slice();
    while (candles.length && candles.at(-1).start_ns >= from) candles.pop();
    candles = candles.concat(aggregateCandles(bars.slice(i), state.barSecs, native));
  } else {
    candles = aggregateCandles(bars, state.barSecs, native);
  }
  aggregateCache = { base: stable, width, native, pct, first: bars[0], last: bars.at(-1)?.start_ns, candles };
  return { ...ranged, candles };
}

function syncTimeframeUi() {
  const select = $("bar-tf");
  const custom = $("bar-tf-custom");
  const editingCustom = Boolean(
    (select && select.value === "custom" && document.activeElement === custom)
    || (select && select.value === "custom" && custom && !custom.classList.contains("hidden") && BAR_PRESETS.includes(state.barSecs))
  );
  if (select && !editingCustom) {
    select.value = BAR_PRESETS.includes(state.barSecs) ? String(state.barSecs) : "custom";
  }
  if (custom && !editingCustom) {
    custom.classList.toggle("hidden", BAR_PRESETS.includes(state.barSecs));
    if (!BAR_PRESETS.includes(state.barSecs)) custom.value = barLabel();
  } else if (custom && editingCustom) {
    custom.classList.remove("hidden");
  }
  const title = $("candle-title");
  if (title) {
    const type = document.getElementById("chart-type")?.value || "candle";
    const names = { candle: "candles", ohlc: "OHLC bars", line: "line", heikin: "Heikin Ashi" };
    const text = `${barLabel()} ${names[type] || "candles"}`;
    if (title.textContent !== text) title.textContent = text;
  }
  const fp = $("fp-title");
  if (fp) fp.textContent = `Volume imprint · latest ${barLabel()} candle`;
}

function snapshotUrl(symbol, candles, range = state.range) {
  return `/api/snapshot?symbol=${symbol}&candles=${candles}&range=${encodeURIComponent(range)}&bar_secs=${nativeBarSecs()}`;
}

function defaultView() {
  return {
    start: 0,
    count: null,
    startNs: null,
    autoFollow: true,
    yAuto: true,
    yLo: null,
    yHi: null,
    hoverX: null,
    hoverY: null,
    dragging: false,
    dragMode: null,
    dragOriginX: 0,
    dragOriginY: 0,
    dragStart: 0,
    dragYLo: 0,
    dragYHi: 0,
    moved: false,
    pointers: new Map(),
    pinchDist: 0,
    pinchCount: 0,
  };
}

function fmt(n, d = 2) {
  if (n === null || n === undefined || Number.isNaN(n)) return "—";
  return Number(n).toLocaleString(undefined, { minimumFractionDigits: d, maximumFractionDigits: d });
}

function fmtTs(ns) {
  if (!ns) return "—";
  return `${fmtDisplayTime(ns, true)} ${displayZoneLabel(ns)}`;
}

function makeTimeFormatters(timeZone) {
  return {
    parts: new Intl.DateTimeFormat("en-US", {
      timeZone, hourCycle: "h23", year: "numeric", month: "short", day: "numeric",
      hour: "2-digit", minute: "2-digit", second: "2-digit",
    }),
    zone: new Intl.DateTimeFormat("en-US", { timeZone, timeZoneName: "short" }),
  };
}
const timeFormatters = { et: makeTimeFormatters(NY_TZ), local: makeTimeFormatters(undefined) };

function displayParts(ns) {
  const formatter = timeFormatters[state.displayTz].parts;
  const parts = formatter.formatToParts(new Date(ns / 1e6));
  const get = (type) => parts.find((p) => p.type === type)?.value || "";
  return {
    year: get("year"),
    month: get("month"),
    day: get("day"),
    hour: get("hour").padStart(2, "0"),
    minute: get("minute").padStart(2, "0"),
    second: get("second").padStart(2, "0"),
    dateKey: `${get("year")}-${get("month")}-${get("day")}`,
  };
}

function fmtDisplayTime(ns, withSeconds) {
  const p = displayParts(ns);
  return withSeconds ? `${p.hour}:${p.minute}:${p.second}` : `${p.hour}:${p.minute}`;
}

function fmtDisplayDate(ns) {
  const p = displayParts(ns);
  return `${p.month} ${p.day}`;
}

function fmtExpiry(ns) {
  if (!ns) return "—";
  return `${fmtDisplayDate(ns)} ${displayZoneLabel(ns)}`;
}

function displayZoneLabel(ns) {
  const formatter = timeFormatters[state.displayTz].zone;
  const parts = formatter.formatToParts(new Date((ns || Date.now() * 1e6) / 1e6));
  return parts.find((p) => p.type === "timeZoneName")?.value || "ET";
}

function liveStatusText() {
  if (state.mode !== "live") return state.source;
  if (state.liveFeed === "connecting") return "LIVE · connecting...";
  if (state.liveFeed === "error") return `LIVE · ${state.liveError || "feed error"}`;
  if (state.liveFeed === "streaming" || state.liveFeed === "simulated") {
    const age = state.lastLiveAgeMs;
    const ageText = age == null ? "waiting for first tick" : `${(age / 1000).toFixed(1)}s ago`;
    const kind = state.liveFeed === "streaming" && !state.staticMode ? "streaming" : "simulated";
    if (state.liveError) return `LIVE · ${kind} (last tick ${ageText}) · ${state.liveError}`;
    return `LIVE · ${kind} (last tick ${ageText})`;
  }
  return state.mode === "live" && (state.source === "sample" || state.staticMode) ? "simulated" : state.source;
}

function applyLiveMeta(msg) {
  if (!msg) return;
  state.loadError = msg.error || null;
  if (msg.live_feed) state.liveFeed = msg.live_feed;
  if (msg.live_error !== undefined) state.liveError = msg.live_error;
  if (msg.last_live_age_ms !== undefined) state.lastLiveAgeMs = msg.last_live_age_ms;
  if (msg.note && state.mode === "live") {
    if ($("banner").textContent !== msg.note) $("banner").textContent = msg.note;
  }
}

function fmtGex(n) {
  if (n === null || n === undefined || Number.isNaN(n)) return "";
  const sign = n >= 0 ? "+" : "-";
  const abs = Math.abs(n);
  if (abs >= 1e9) return `${sign}$${(abs / 1e9).toFixed(1)}B`;
  if (abs >= 1e6) return `${sign}$${(abs / 1e6).toFixed(1)}M`;
  if (abs >= 1e3) return `${sign}$${(abs / 1e3).toFixed(1)}K`;
  return `${sign}$${abs.toFixed(0)}`;
}

function layerOn(id) {
  const el = $(id);
  return !el || el.checked;
}

function chartHeight() {
  const base = (typeof imprintActive === "function" && imprintActive())
    ? (window.innerWidth <= 640 ? 540 : 640)
    : (window.innerWidth <= 640 ? 360 : 500);
  return base + (state.headerCollapsed ? Math.max(0, state.headerReclaimPx || 0) : 0);
}

function syncHeaderMini() {
  setText("header-mini-symbol", state.symbol);
  const last = state.snapshot?.last_price;
  setText("header-mini-last", last == null ? "—" : fmt(last));
  const mini = $("header-mini");
  if (mini) mini.classList.toggle("live", state.mode === "live");
}

function measureExpandedHeaderHeight() {
  const topbar = document.querySelector(".topbar");
  if (!topbar) return 0;
  const collapsed = document.body.classList.contains("header-collapsed")
    || document.documentElement.classList.contains("header-collapsed");
  if (!collapsed) return topbar.getBoundingClientRect().height;
  document.documentElement.classList.remove("header-collapsed");
  document.body.classList.remove("header-collapsed");
  const height = topbar.getBoundingClientRect().height;
  document.documentElement.classList.add("header-collapsed");
  document.body.classList.add("header-collapsed");
  return height;
}

function updateHeaderReclaim() {
  const mini = $("header-mini");
  if (!state.headerCollapsed) {
    const topbar = document.querySelector(".topbar");
    state.headerExpandedPx = topbar ? topbar.getBoundingClientRect().height : 0;
    state.headerReclaimPx = 0;
    return;
  }
  const expanded = state.headerExpandedPx > 0 ? state.headerExpandedPx : measureExpandedHeaderHeight();
  state.headerExpandedPx = expanded;
  if (mini) mini.hidden = false;
  const miniH = mini ? Math.max(mini.getBoundingClientRect().height, 28) : 28;
  state.headerReclaimPx = Math.max(0, expanded - miniH);
}

function resizeChart() {
  updateHeaderReclaim();
  if (state.snapshot) {
    drawChart(state.snapshot);
    if (layerOn("show-vp")) drawProfile(state.snapshot);
  }
  scheduleDraw();
}

function setHeaderCollapsed(collapsed, opts = {}) {
  const persist = opts.persist !== false;
  if (collapsed && !state.headerCollapsed) {
    const topbar = document.querySelector(".topbar");
    const visibleH = topbar ? topbar.getBoundingClientRect().height : 0;
    state.headerExpandedPx = visibleH > 0 ? visibleH : measureExpandedHeaderHeight();
  }
  state.headerCollapsed = !!collapsed;
  document.documentElement.classList.toggle("header-collapsed", state.headerCollapsed);
  document.body.classList.toggle("header-collapsed", state.headerCollapsed);
  const mini = $("header-mini");
  if (mini) mini.hidden = !state.headerCollapsed;
  updateHeaderReclaim();
  syncHeaderMini();
  if (persist) {
    try { localStorage.setItem("flowline.headerCollapsed", state.headerCollapsed ? "1" : "0"); } catch {}
  }
  if (opts.redraw !== false) resizeChart();
}

function loadHeaderCollapsed() {
  let collapsed = false;
  try { collapsed = localStorage.getItem("flowline.headerCollapsed") === "1"; } catch {}
  setHeaderCollapsed(collapsed, { persist: false, redraw: false });
}

const canvasSurfaceCache = new WeakMap();

function prepareCanvas(canvas, cssHeight) {
  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  const cssW = Math.max(1, Math.floor(canvas.clientWidth || canvas.parentElement?.clientWidth || 320));
  const cssH = Math.max(1, Math.floor(cssHeight));
  canvas.style.height = `${cssH}px`;
  const prev = canvasSurfaceCache.get(canvas);
  if (!prev || prev.cssW !== cssW || prev.cssH !== cssH || prev.dpr !== dpr) {
    canvas.width = Math.floor(cssW * dpr);
    canvas.height = Math.floor(cssH * dpr);
    canvasSurfaceCache.set(canvas, { cssW, cssH, dpr });
  }
  const ctx = canvas.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, cssW, cssH);
  return { ctx, w: cssW, h: cssH };
}

let historyAbort = null;
let pollBackoffMs = 1000;
let nextPollAt = 0;
let wsResyncUntil = 0;
let previousView = null;

function rememberView() {
  if (previousView || !state.baseSnapshot || state.baseSnapshot.root !== state.symbol) return;
  const { range, barSecs, nativeBarSecs, baseSnapshot, generation, source, view } = state;
  previousView = { range, barSecs, nativeBarSecs, baseSnapshot, generation, source, view };
}

function restoreView() {
  if (!previousView || previousView.baseSnapshot.root !== state.symbol) return false;
  Object.assign(state, previousView);
  previousView = null;
  aggregateCache = null;
  persistPrefs();
  applySnapshot(state.baseSnapshot, state.historyError, { forcePanels: true });
  return true;
}

async function readJson(url, options = {}) {
  const ctrl = new AbortController();
  const { timeoutMs = 20000, signal: parent, ...init } = options;
  const timer = setTimeout(() => ctrl.abort(), timeoutMs);
  const cancel = () => ctrl.abort();
  if (parent?.aborted) cancel();
  else parent?.addEventListener("abort", cancel, { once: true });
  try {
    const res = await fetch(url, { ...init, signal: ctrl.signal });
    if (!res.ok) {
      const body = await res.json().catch(() => ({}));
      const error = new Error(body.error || `${url} ${res.status}`);
      error.status = res.status;
      throw error;
    }
    return await res.json();
  } catch (err) {
    if (ctrl.signal.aborted && !parent?.aborted) throw new Error("Request timed out");
    throw err;
  } finally {
    parent?.removeEventListener("abort", cancel);
    clearTimeout(timer);
  }
}

async function loadStaticBody(symbol) {
  if (!state.bases[symbol]) {
    state.bases[symbol] = await readJson(`/sample-${symbol.toLowerCase()}.json`);
  }
  return state.bases[symbol];
}

async function detectBackend() {
  try {
    const body = await readJson("/api/health");
    state.staticMode = body.ok !== true;
  } catch {
    state.staticMode = true;
  }
}

function rangeCandleLimit(range = state.range) {
  const hours = RANGE_HOURS[range] || parseLookbackHours(range) || 24;
  const native = nativeBarSecs();
  const needed = Math.ceil((hours * 3600) / native) + 32;
  return Math.min(45000, Math.max(RANGE_CANDLES[range] || 0, needed, 20));
}

function filterSnapshotRange(snap, range = state.range) {
  if (!snap) return snap;
  const candles = snap.candles || [];
  if (!candles.length) return snap;
  const hours = RANGE_HOURS[range] || parseLookbackHours(range) || 24;
  const last = snap.last_ts || candles.at(-1).start_ns;
  const width = (state.barSecs || state.nativeBarSecs || BASE_BAR_SECS) * 1e9;
  const startNs = Math.floor((last - hours * 3600e9) / width) * width;
  let first = Math.max(0, candles.length - rangeCandleLimit(range));
  while (first < candles.length && candles[first].start_ns < startNs) first++;
  const next = { ...snap, candles: first ? candles.slice(first) : candles };
  const keep = (ts) => ts >= startNs;
  const fromTime = (events) => {
    const list = events || [];
    let lo = 0;
    let hi = list.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if ((list[mid].ts_event || 0) < startNs) lo = mid + 1;
      else hi = mid;
    }
    return lo ? list.slice(lo) : list;
  };
  next.sweeps = fromTime(snap.sweeps);
  next.absorptions = fromTime(snap.absorptions);
  next.sweep_absorptions = (snap.sweep_absorptions || []).filter(e => e.zone_end_ns == null || keep(e.zone_end_ns) || keep(e.ts_event));
  next.confluence = fromTime(snap.confluence);
  next.big_trades = fromTime(snap.big_trades);
  next.options_flow = fromTime(snap.options_flow);
  return next;
}

function bumpDataRevision(changedFrom = null) {
  state.dataRevision += 1;
  if (typeof invalidateChartCaches === "function") invalidateChartCaches(changedFrom);
}

function setLoading(on, message) {
  state.loading = on;
  const banner = $("banner");
  banner.classList.toggle("loading", on);
  if (message) banner.textContent = message;
  const pill = $("load-pill");
  if (pill) {
    pill.classList.toggle("hidden", !on);
    if (message) pill.textContent = message;
  }
}

function progressMessage(body, symbol = state.symbol, range = state.range) {
  const done = body?.chunks_completed ?? 0;
  const total = body?.chunks_total ?? 0;
  const label = `${symbol} ${String(range || "").toUpperCase()}`;
  const stage = body?.progress_stage || "";
  const source = stage === "sample" ? "sample tape" : stage === "dbn" ? "DBN files" : stage === "cache" || body?.cache_hit ? "cache" : (body?.source === "sample" ? "sample tape" : "Databento");
  if (total > 0) return `Loading ${label} from ${source} (${done}/${total} chunks)…`;
  if (body?.progress_stage) return `Loading ${label} (${body.progress_stage})…`;
  return `Loading ${label}…`;
}

function updateCacheUi(body) {
  if (body && typeof body.cache_enabled === "boolean") state.cacheEnabled = body.cache_enabled;
  if (body && typeof body.cache_hit === "boolean") state.cacheHit = body.cache_hit;
  const badge = $("cache-badge");
  if (badge) {
    if (state.loading) badge.textContent = "loading";
    else if (state.cacheHit || body?.source === "cache") badge.textContent = "Cached";
    else if (state.source === "databento") badge.textContent = "Live fetch";
    else badge.textContent = state.cacheEnabled ? "On" : "Off";
  }
  const toggle = $("cache-toggle");
  if (toggle) toggle.textContent = state.cacheEnabled ? "Cache: On" : "Cache: Off";
}

function releaseSnapshotMemory() {
  previousView = null;
  aggregateCache = null;
  if (typeof releaseChartCaches === "function") releaseChartCaches();
  state.streamReady = false;
  state.generation = 0;
  state.snapshot = null;
  state.baseSnapshot = null;
  state.hits = [];
  const other = state.symbol === "ES" ? "NQ" : "ES";
  if (state.bases[other]) delete state.bases[other];
}

function acceptEnvelope(body, snap) {
  if (body.loading || !snap || snap.root !== state.symbol ||
      body.range !== state.range || body.native_bar_secs !== nativeBarSecs() ||
      body.generation < state.generation) return false;
  previousView = null;
  state.historyFailed = false;
  state.generation = body.generation;
  state.mode = body.mode;
  state.source = body.source;
  state.nativeBarSecs = body.native_bar_secs;
  applyLiveMeta(body);
  setLoading(false);
  updateCacheUi(body);
  applySnapshot(snap, body.note, { forcePanels: true });
  return true;
}

function requestStream() {
  state.streamReady = false;
  if (liveSocket?.readyState === 1) {
    wsResyncUntil = Date.now() + 5000;
    liveSocket.send(JSON.stringify({
      symbol: state.symbol, range: state.range, bar_secs: String(nativeBarSecs()), resync: true,
    }));
  } else {
    wsResyncUntil = 0;
  }
}

async function loadHistory(range, refresh = false, poll = false) {
  if (poll && (pollInFlight || state.historyLoadInFlight || modePending || state.historyFailed || Date.now() < wsResyncUntil)) return;
  if (poll && Date.now() < nextPollAt) return;
  if (!poll) {
    if (range !== state.range) rememberView();
    state.historyError = null;
    state.historyFailed = false;
    historyAbort?.abort();
    historyAbort = new AbortController();
  }
  const seq = ++snapshotSeq;
  const symbol = state.symbol;
  const width = nativeBarSecs();
  const current = () => seq === snapshotSeq && symbol === state.symbol &&
    range === state.range && width === nativeBarSecs();
  state.range = range;
  if (!poll) syncRangeUi();
  state.historyLoadInFlight = !poll;
  if (poll) pollInFlight = true;
  if (!poll) {
    state.generation = 0;
    persistPrefs();
    state.streamReady = false;
    if (!refresh) state.view = defaultView();
    setLoading(true, `Loading ${symbol} ${range.toUpperCase()} history…`);
  }
  try {
    if (state.staticMode) {
      const body = await loadStaticBody(symbol);
      if (!current() || body.snapshot?.root !== symbol) return;
      state.source = "sample";
      const snap = state.mode === "live" ? (state.liveSnap ??= structuredClone(body.snapshot)) : body.snapshot;
      previousView = null;
      applySnapshot(snap, staticNote(), { forcePanels: true });
      return;
    }
    const url = snapshotUrl(symbol, rangeCandleLimit(range), range);
    const signal = poll ? undefined : historyAbort?.signal;
    const initialUrl = refresh ? url.replace("/snapshot?", "/history?") + "&refresh=true"
      : poll ? url : url + "&retry=true";
    let body = await readJson(initialUrl, { signal });
    if (!current()) return;
    if (body.loading) {
      setLoading(true, progressMessage(body));
      let painted = "";
      // Paint whatever chunks have arrived instead of waiting for the full lookback.
      while (current() && body.loading) {
        const stamp = `${body.chunks_completed}|${body.snapshot?.candles?.length || 0}|${body.snapshot?.last_ts || 0}`;
        if (body.snapshot?.root === symbol && stamp !== painted) {
          painted = stamp;
          state.mode = body.mode;
          state.source = body.source;
          state.nativeBarSecs = body.native_bar_secs;
          applyLiveMeta(body);
          applySnapshot(body.snapshot, progressMessage(body), { forcePanels: true });
          setLoading(true, progressMessage(body));
        }
        await new Promise((resolve) => setTimeout(resolve, 500));
        if (!current()) return;
        body = await readJson(url, { signal });
      }
      if (!current()) return;
    }
    if (acceptEnvelope(body, body.snapshot)) {
      pollBackoffMs = 1000;
      if (!poll && !refresh && state.view.count == null && typeof ensureImprintViewport === "function") ensureImprintViewport();
      if (!poll) requestStream();
    }
  } catch (err) {
    if (current()) {
      pollBackoffMs = Math.min(8000, pollBackoffMs * 2);
      nextPollAt = Date.now() + pollBackoffMs;
      const message = `Could not load ${symbol} ${range.toUpperCase()} at ${barLabel()}. ${err.message || err}`;
      const restored = restoreView();
      if (restored || !poll) {
        state.historyError = restored ? `${message} Showing ${state.range.toUpperCase()} at ${barLabel()}.` : message;
      }
      state.historyFailed = !restored && !refresh && err.status === 502;
      $("banner").textContent = state.historyError || message;
      if (refresh || restored) requestStream();
    }
  } finally {
    if (poll) pollInFlight = false;
    if (seq === snapshotSeq) {
      state.historyLoadInFlight = false;
      setLoading(false);
      updateCacheUi();
    }
  }
}

function staticNote() {
  if (state.mode === "live") {
    return "Published sample view: simulated live ticks on the built-in ES/NQ tape. The Rust analytics server is not running on this host.";
  }
  return "Published sample view of the built-in ES/NQ tape. Run the Rust server locally for Databento history, DBN files, and live streaming.";
}

function scheduleDraw() {
  if (drawQueued) return;
  if (document.hidden) {
    drawPendingWhileHidden = true;
    return;
  }
  drawPendingWhileHidden = false;
  drawQueued = true;
  raf(() => {
    drawQueued = false;
    if (state.snapshot) drawChart(state.snapshot);
  });
}

function renderCrosshairOverlay() {
  if (!state.snapshot || !state.chartGeom) return;
  const overlay = $("chart-overlay");
  if (!overlay) return;
  const { ctx, w, h } = prepareCanvas(overlay, chartHeight());
  drawCrosshairOverlay(ctx, state.snapshot, { ...state.chartGeom, w, h });
}

function scheduleCrosshairDraw() {
  if (crosshairQueued) return;
  crosshairQueued = true;
  raf(() => {
    crosshairQueued = false;
    renderCrosshairOverlay();
  });
}

function setText(id, value) {
  const el = $(id);
  if (el && el.textContent !== String(value)) el.textContent = value;
}

function resetPriceScale() {
  state.view.yAuto = true;
  state.view.yLo = null;
  state.view.yHi = null;
  const autoY = $("zoom-autoy");
  if (autoY) autoY.classList.add("active");
}

function applySnapshot(snap, note, opts = {}) {
  if (!snap || snap.root !== state.symbol) return;
  if (state.baseSnapshot && snap === state.snapshot && snap !== state.baseSnapshot) {
    snap = state.baseSnapshot;
  }
  const prevRoot = state.snapshot?.root;
  if (prevRoot && snap.root && prevRoot !== snap.root) {
    resetPriceScale();
  }
  if (state.staticMode) state.nativeBarSecs = BASE_BAR_SECS;
  state.baseSnapshot = snap;
  bumpDataRevision(opts.changedFrom ?? null);
  const view = viewSnapshot(opts.ranged);
  const prev = state.snapshot?.candles || [];
  state.snapshot = view;
  snap = view;
  reanchorView(prev, snap.candles || []);
  syncTimeframeUi();
  setText("last-price", fmt(snap.last_price));
  syncHeaderMini();
  setText("cvd", snap.cvd);
  $("cvd").style.color = snap.cvd >= 0 ? "var(--green)" : "var(--red)";
  setText("poc", fmt(snap.volume_profile?.poc));
  setText("source", liveStatusText());
  const banner = state.historyError || state.loadError || note || bannerText();
  if ($("banner").textContent !== banner) $("banner").textContent = banner;
  $("mode-hist").classList.toggle("active", state.mode === "historical");
  $("mode-live").classList.toggle("active", state.mode === "live");
  syncRangeUi();
  const autoY = $("zoom-autoy");
  if (autoY) autoY.classList.toggle("active", state.view.yAuto);
  syncScrollLockUi();
  syncInvertScrollUi();
  if (snap.volume_profile) {
    setText("vp-meta", `7-day range · VA ${fmt(snap.volume_profile.val)} – ${fmt(snap.volume_profile.vah)}`);
  }
  $("vp-panel").classList.toggle("hidden-panel", !layerOn("show-vp"));
  $("tpo-panel").classList.toggle("hidden-panel", !layerOn("show-tpo"));
  if (state.mode === "live" && !opts.forcePanels && typeof evaluateAlerts === "function") {
    evaluateAlerts(state.baseSnapshot || snap, state.symbol);
  }
  scheduleDraw();
  const liveTick = state.mode === "live" && !opts.forcePanels;
  const now = Date.now();
  if (liveTick && now - lastPanelMs < 1000) return;
  lastPanelMs = now;
  if (!document.hidden) {
    if (layerOn("show-vp")) drawProfile(snap);
    if (layerOn("show-tpo")) drawTpo(snap);
    renderFeeds(snap);
    renderOptions(snap);
    renderGex(snap);
    renderFootprint(snap);
  }
}

// A frame contains exactly the appended positions. Never key a print by
// its rounded JavaScript nanosecond timestamp.
function mergeEvents(existing, incoming, retained) {
  const hasCap = Number.isFinite(retained) && retained >= 0;
  if (!incoming?.length && (!hasCap || (existing?.length || 0) <= retained)) {
    return existing || [];
  }
  const out = existing || [];
  for (const item of incoming || []) out.push(item);
  if (hasCap && out.length > retained) out.splice(0, out.length - retained);
  return out;
}

function mergeTailCandles(existing, tail) {
  const out = existing || [];
  for (const candle of tail || []) {
    let found = -1;
    for (let i = out.length - 1; i >= 0 && i >= out.length - 8; i--) {
      if (out[i].start_ns === candle.start_ns) {
        found = i;
        break;
      }
    }
    if (found >= 0) out[found] = candle;
    else if (!out.length || candle.start_ns >= out[out.length - 1].start_ns) out.push(candle);
  }
  if (out.length > 45000) out.splice(0, out.length - 45000);
  return out;
}

function applyDelta(msg) {
  if (msg.seq <= state.wsSeq || msg.symbol !== state.symbol) return;
  if (!state.baseSnapshot || msg.seq !== state.wsSeq + 1 || msg.generation !== state.generation) {
    requestStream();
    return;
  }
  state.wsSeq = msg.seq;
  state.mode = msg.mode;
  state.source = msg.source;
  const snap = state.baseSnapshot || state.snapshot;
  if (msg.last_price !== undefined) snap.last_price = msg.last_price;
  if (msg.last_ts !== undefined) snap.last_ts = msg.last_ts;
  if (msg.cvd !== undefined) snap.cvd = msg.cvd;
  if (msg.poc !== undefined) {
    snap.volume_profile = snap.volume_profile || {};
    snap.volume_profile.poc = msg.poc;
  }
  if (msg.candles) snap.candles = mergeTailCandles(snap.candles, msg.candles);
  for (const key of ["sweeps", "absorptions", "big_trades", "options_flow"]) {
    if (msg[key]) snap[key] = mergeEvents(snap[key], msg[key], msg[key + "_len"]);
  }
  for (const key of ["sweep_absorptions", "volume_profile", "tpo", "gex", "symbols",
                     "session", "hvn", "lvn", "old_hvn", "confluence", "offsets"]) {
    if (Object.hasOwn(msg, key)) snap[key] = msg[key];
  }
  let changedFrom = Infinity;
  for (const candle of msg.candles || []) changedFrom = Math.min(changedFrom, candle.start_ns);
  const width = (state.barSecs || state.nativeBarSecs || BASE_BAR_SECS) * 1e9;
  if (Number.isFinite(changedFrom)) changedFrom = Math.floor(changedFrom / width) * width;
  // Drop expired data from the retained live snapshot as well as the view.
  Object.assign(snap, filterSnapshotRange(snap));
  updateCacheUi(msg);
  applyLiveMeta(msg);
  applySnapshot(snap, msg.note, { ranged: { ...snap }, changedFrom });
}

function bannerText() {
  if (state.staticMode) return staticNote();
  if (state.mode === "live") {
    if (state.liveFeed === "connecting") return "LIVE · connecting...";
    if (state.liveFeed === "error") return `LIVE · ${state.liveError || "feed error"}`;
    if (state.source === "sample" || state.liveFeed === "simulated") {
      return "LIVE · simulated tick stream on the built-in sample. No DATABENTO_API_KEY is set.";
    }
    return "LIVE · streaming";
  }
  return `${state.mode} · ${state.source}`;
}

function clamp(n, lo, hi) {
  return Math.max(lo, Math.min(hi, n));
}

function visibleCount(candles) {
  const n = candles.length;
  const minCount = Math.min(MIN_VISIBLE_BARS, n);
  const count = state.view.count == null ? Math.min(DEFAULT_VISIBLE_BARS, n) : state.view.count;
  return clamp(count, minCount, n);
}

function reanchorView(prevCandles, nextCandles) {
  const n = nextCandles.length;
  if (!n) return;
  const count = visibleCount(nextCandles);
  if (state.view.autoFollow || state.view.startNs == null || !prevCandles.length) {
    state.view.start = Math.max(0, n - count);
    state.view.startNs = nextCandles[Math.floor(state.view.start)]?.start_ns ?? nextCandles[0].start_ns;
    updateFollowButton();
    return;
  }
  const frac = state.view.start - Math.floor(state.view.start);
  let lo = 0;
  let hi = nextCandles.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (nextCandles[mid].start_ns < state.view.startNs) lo = mid + 1;
    else hi = mid;
  }
  let idx = lo < nextCandles.length ? lo : -1;
  if (idx < 0) idx = Math.max(0, n - count);
  state.view.start = clamp(idx + frac, 0, Math.max(0, n - count));
  const edge = nextCandles[Math.floor(state.view.start)];
  state.view.startNs = edge ? edge.start_ns : nextCandles[0].start_ns;
  if (state.view.start + count >= n - 0.35) {
    state.view.autoFollow = true;
    state.view.start = Math.max(0, n - count);
  }
  updateFollowButton();
}

function syncFollowFromStart(candles) {
  const n = candles.length;
  const count = visibleCount(candles);
  state.view.count = count;
  state.view.start = clamp(state.view.start, 0, Math.max(0, n - count));
  const nearRight = state.view.start + count >= n - 0.35;
  state.view.autoFollow = nearRight;
  if (nearRight) state.view.start = Math.max(0, n - count);
  const edge = candles[Math.floor(state.view.start)];
  state.view.startNs = edge ? edge.start_ns : null;
  updateFollowButton();
}

function updateFollowButton() {
  const btn = $("zoom-follow");
  if (btn) btn.classList.toggle("hidden", state.view.autoFollow);
}

function resetChartView() {
  const candles = state.snapshot?.candles || [];
  const fallback = (typeof imprintActive === "function" && imprintActive()) ? 18 : DEFAULT_VISIBLE_BARS;
  state.view.count = candles.length ? Math.min(fallback, candles.length) : null;
  state.view.autoFollow = true;
  state.view.yAuto = true;
  state.view.yLo = null;
  state.view.yHi = null;
  state.view.start = Math.max(0, candles.length - (state.view.count || 0));
  state.view.startNs = candles[Math.floor(state.view.start)]?.start_ns ?? null;
  updateFollowButton();
  const autoY = $("zoom-autoy");
  if (autoY) autoY.classList.add("active");
  if (state.snapshot) scheduleDraw();
}

function followLatest() {
  const candles = state.snapshot?.candles || [];
  const count = visibleCount(candles);
  state.view.autoFollow = true;
  state.view.count = count;
  state.view.start = Math.max(0, candles.length - count);
  state.view.startNs = candles[Math.floor(state.view.start)]?.start_ns ?? null;
  updateFollowButton();
  if (state.snapshot) scheduleDraw();
}

function keyGexLevels(snap) {
  return (snap.gex?.levels || []).filter((lvl) => lvl.kind === "call_wall" || lvl.kind === "put_wall" || lvl.kind === "gamma_flip");
}

function gexChartLevels(snap) {
  const levels = [...(snap.gex?.levels || [])];
  const seen = new Set(levels.map((lvl) => `${lvl.kind}:${Math.round((lvl.price || 0) * 100)}`));
  const wallPrices = new Set(
    levels.filter((lvl) => lvl.kind === "call_wall" || lvl.kind === "put_wall").map((lvl) => Math.round(lvl.price * 100))
  );
  for (const strike of snap.gex?.strikes || []) {
    if (!strike || strike.net_gex == null || Math.abs(strike.net_gex) <= 0) continue;
    const key = Math.round(strike.strike * 100);
    if (wallPrices.has(key)) continue;
    const id = `major:${key}`;
    if (seen.has(id) || levels.some((lvl) => Math.abs(lvl.price - strike.strike) < 1e-9 && lvl.kind === "major")) continue;
    levels.push({
      kind: "major",
      price: strike.strike,
      net_gex: strike.net_gex,
      label: `GEX · ${Math.round(strike.strike)} · ${fmtGex(strike.net_gex)}`,
    });
    seen.add(id);
  }
  return levels;
}

function autoPriceRange(snap, candles, start, count) {
  const n = candles.length;
  const i0 = Math.max(0, Math.floor(start));
  const i1 = Math.min(n - 1, Math.ceil(start + count) - 1);
  let lo = Infinity, hi = -Infinity;
  for (let i = i0; i <= i1; i++) {
    lo = Math.min(lo, candles[i].low);
    hi = Math.max(hi, candles[i].high);
  }
  if (!Number.isFinite(lo)) return { lo: 0, hi: 1 };
  const imprintOn = typeof imprintActive === "function" && imprintActive();
  if (layerOn("show-gex") && !imprintOn) {
    // Keep auto-Y on the visible candles. A wall just outside the bar range can
    // still join the scale; farther strikes stay as edge markers so they cannot
    // flatten the candles.
    const span = Math.max(hi - lo, 0);
    const near = Math.max(span * 0.12, 0.5);
    for (const lvl of keyGexLevels(snap)) {
      if (lvl.price >= lo - near && lvl.price <= hi + near) {
        lo = Math.min(lo, lvl.price);
        hi = Math.max(hi, lvl.price);
      }
    }
  }
  const pad = imprintOn ? Math.max((hi - lo) * 0.12, (imprintTickSize(snap) || 0.25) * 2) : ((hi - lo) * 0.07 || 1);
  return { lo: lo - pad, hi: hi + pad };
}

function currentPriceRange(snap, candles, start, count) {
  if (!state.view.yAuto && state.view.yLo != null && state.view.yHi != null && state.view.yHi > state.view.yLo) {
    return { lo: state.view.yLo, hi: state.view.yHi };
  }
  const range = autoPriceRange(snap, candles, start, count);
  state.view.yLo = range.lo;
  state.view.yHi = range.hi;
  return range;
}

function candleIndex(candles, ts) {
  if (!candles.length) return -1;
  if (ts < candles[0].start_ns) return -1;
  const lastEnd = candles.at(-1).start_ns + candleNs();
  if (ts > lastEnd) return candles.length - 1;
  let lo = 0;
  let hi = candles.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const start = candles[mid].start_ns;
    const next = mid === candles.length - 1 ? start + candleNs() : candles[mid + 1].start_ns;
    if (ts < start) hi = mid - 1;
    else if (ts >= next) lo = mid + 1;
    else return mid;
  }
  return Math.max(0, Math.min(candles.length - 1, lo));
}

function nearestCandleClose(candles, ts) {
  const idx = candleIndex(candles, ts);
  return idx >= 0 ? candles[idx].close : null;
}

function bubbleRadius(size, minSize, maxSize) {
  const t = Math.max(0, Math.min(1, (size - minSize) / Math.max(1, maxSize - minSize)));
  return 5 + t * 9;
}

function scaledBubbleRadius(size, minSize, maxSize, slot) {
  const base = bubbleRadius(size, minSize, maxSize);
  const cap = Math.max(2.8, Math.min(9, (slot || 12) * 0.30));
  return Math.min(base, cap);
}

function resetChartLabels() {
  state.chartLabels = [];
}

function addChartLabel(side, y, price, color, name, text) {
  if (!Number.isFinite(y) || !(name || text)) return;
  state.chartLabels = state.chartLabels || [];
  state.chartLabels.push({ side, y, price, color, name: name || text, text: text || `${name} ${fmt(price)}` });
}

function flushChartLabels(ctx, geom) {
  const labels = state.chartLabels || [];
  if (!labels.length) return;
  const tick = snapTick(geom);
  ["left", "right"].forEach((side) => {
    const raw = labels.filter((item) => item.side === side).sort((a, b) => a.y - b.y);
    const groups = [];
    raw.forEach((item) => {
      const hit = groups.find((group) => Math.abs(group.price - item.price) <= tick * 0.51);
      if (hit) {
        if (!hit.names.includes(item.name)) hit.names.push(item.name);
        hit.price = item.price;
        hit.y = Math.min(hit.y, item.y);
      } else {
        groups.push({ y: item.y, price: item.price, color: item.color, names: [item.name], text: item.text });
      }
    });
    groups.sort((a, b) => a.y - b.y);
    const placed = [];
    groups.forEach((group) => {
      let labelY = group.y;
      let guard = 0;
      while (placed.some((prev) => Math.abs(labelY - prev) < 13) && guard < 24) {
        labelY += 13;
        guard += 1;
      }
      if (labelY > geom.bottom - 4) {
        labelY = group.y;
        guard = 0;
        while (placed.some((prev) => Math.abs(labelY - prev) < 13) && guard < 24) {
          labelY -= 13;
          guard += 1;
        }
      }
      if (labelY < geom.top + 10 || labelY > geom.bottom - 4 || placed.some(y => Math.abs(labelY - y) < 13)) return;
      placed.push(labelY);
      const text = group.names.length > 1 ? `${group.names.join(" · ")} ${fmt(group.price)}` : group.text;
      ctx.font = "10px sans-serif";
      const tw = ctx.measureText(text).width;
      const tx = side === "right" ? Math.max(geom.left + 4, geom.right - tw - 8) : geom.left + 4;
      ctx.fillStyle = "rgba(13,20,28,.82)";
      ctx.fillRect(tx - 3, labelY - 10, tw + 6, 13);
      ctx.fillStyle = group.color;
      ctx.fillText(text, tx, labelY);
    });
  });
}

function snapTick(geom) {
  return geom?.tickSize || state.snapshot?.volume_profile?.tick_size || 0.25;
}

function clusterChartBubbles(items, slot) {
  const tick = state.snapshot?.volume_profile?.tick_size || 0.25;
  const merged = [];
  items
    .slice()
    .sort((a, b) => a.idx - b.idx || a.price - b.price)
    .forEach((item) => {
      const hit = merged.find((prev) => prev.idx === item.idx && prev.kind === item.kind && prev.side === item.side && Math.abs(prev.price - item.price) <= tick * 2);
      if (hit) {
        const total = hit.size + item.size;
        hit.price = (hit.price * hit.size + item.price * item.size) / Math.max(1, total);
        hit.size = total;
        hit.ring = hit.ring || item.ring;
        hit.lines = hit.lines.concat(item.lines || []);
        hit.title = `${hit.title} + ${item.title}`;
      } else {
        merged.push({ ...item, lines: [...(item.lines || [])] });
      }
    });
  merged.forEach((item, i) => {
    const overlap = merged.find((prev, j) => j < i && prev.idx === item.idx && Math.abs(prev.price - item.price) <= tick * 3);
    item.xOff = overlap ? (item.side === "buy" ? -Math.max(4, slot * 0.22) : Math.max(4, slot * 0.22)) : 0;
  });
  return merged;
}

function drawClusteredBubbles(ctx, bubbles, geom) {
  const slot = geom.slot || 12;
  const showText = slot >= 16;
  clusterChartBubbles(bubbles, slot).forEach((item) => {
    const x = geom.xAt(item.idx) + (item.xOff || 0);
    if (x < geom.left - 10 || x > geom.right + 10) return;
    const yy = geom.y(item.price);
    const r = scaledBubbleRadius(item.size, item.minSize, item.maxSize, slot);
    ctx.beginPath();
    ctx.fillStyle = item.side === "buy" ? "rgba(61,214,140,.85)" : "rgba(255,107,122,.85)";
    ctx.arc(x, yy, r, 0, Math.PI * 2);
    ctx.fill();
    ctx.strokeStyle = item.ring ? "#f5d76e" : (item.side === "buy" ? "#d9ffe9" : "#ffd6db");
    ctx.lineWidth = item.ring ? 2 : 1.4;
    ctx.stroke();
    if (showText && r >= 6.5) {
      const txt = String(item.size);
      ctx.fillStyle = "#0d141c";
      ctx.font = "9px sans-serif";
      ctx.fillText(txt, x - ctx.measureText(txt).width / 2, yy + 3);
    }
    state.hits.push({
      x, y: yy, r: r + 3, kind: item.kind,
      title: item.title,
      lines: item.lines,
    });
  });
}

function layoutChart(w, h, candles) {
  const imprint = typeof imprintActive === "function" && imprintActive();
  const summaryW = imprint && imprintState.summary !== "off" ? 118 : 0;
  const totalsH = imprint && imprintState.totals ? 92 : 0;
  const left = imprint && imprintState.totals ? 46 : 8;
  const right = w - 86 - summaryW;
  const top = 16;
  const axisH = 28;
  const bottom = h - axisH - totalsH;
  const n = candles.length;
  const count = visibleCount(candles);
  let start = state.view.autoFollow ? Math.max(0, n - count) : state.view.start;
  start = clamp(start, 0, Math.max(0, n - count));
  state.view.start = start;
  state.view.count = count;
  const slot = (right - left) / Math.max(count, 1);
  const xAt = (idx) => left + (idx - start + 0.5) * slot;
  return { left, right, top, bottom, axisH, start, count, slot, xAt, n, summaryW, totalsH, axisX: w - 80 };
}

function chartTypeId() {
  const el = document.getElementById("chart-type");
  if (el?.value) return el.value;
  try {
    return localStorage.getItem("flowline.chartType") || "candle";
  } catch {
    return "candle";
  }
}

function displayCandlesForChart(candles) {
  if (typeof displayCandlesCached === "function") return displayCandlesCached(candles, chartTypeId());
  return transformDisplayCandles(candles, chartTypeId());
}

function indicatorBundle(candles) {
  const flags = [
    state.barSecs,
    state.range,
    document.getElementById("ind-sma")?.checked ? 1 : 0,
    document.getElementById("ind-ema")?.checked ? 1 : 0,
    document.getElementById("ind-vwap")?.checked ? 1 : 0,
  ].join(":");
  if (typeof indicatorBundleCached === "function") return indicatorBundleCached(candles, flags);
  return {
    sma20: document.getElementById("ind-sma")?.checked ? computeSma(candles, 20) : null,
    ema50: document.getElementById("ind-ema")?.checked ? computeEma(candles, 50) : null,
    vwap: document.getElementById("ind-vwap")?.checked ? computeSessionVwap(candles) : null,
  };
}

function drawChart(snap) {
  const deltaLabels = [];
  const canvas = $("chart");
  canvas.classList.toggle("imprint-on", typeof imprintActive === "function" && imprintActive());
  const { ctx, w, h } = prepareCanvas(canvas, chartHeight());
  const rawCandles = snap.candles || [];
  const candles = displayCandlesForChart(rawCandles);
  state.hits = [];
  if (!candles.length) return;
  const geom = layoutChart(w, h, candles);
  const { left, right, top, bottom, start, count, slot, xAt } = geom;
  const { lo, hi } = currentPriceRange(snap, candles, start, count);
  const y = (px) => top + (hi - px) / (hi - lo) * (bottom - top);
  const barNs = candleNs();
  state.chartGeom = {
    ...geom, left, right, top, bottom, lo, hi, slot, start, count, candles, w, h, xAt, y,
    barNs, tickSize: snap.volume_profile?.tick_size || 0.25,
  };

  ctx.strokeStyle = "#223044";
  ctx.fillStyle = "#8ea0b5";
  ctx.font = "11px sans-serif";
  const yTicks = [];
  for (let i = 0; i <= 4; i++) {
    const px = lo + (hi - lo) * i / 4;
    const yy = y(px);
    yTicks.push(yy);
    ctx.beginPath(); ctx.moveTo(left, yy); ctx.lineTo(right, yy); ctx.stroke();
    ctx.fillText(fmt(px), (geom.axisX || right + 6), yy + 3);
  }

  const timeTicks = buildTimeTicks(candles, geom);
  drawTimescale(ctx, geom, timeTicks, h);

  ctx.save();
  ctx.beginPath();
  ctx.rect(left, top, right - left, bottom - top);
  ctx.clip();
  resetChartLabels();

  if (layerOn("show-session")) drawSessionMap(ctx, snap, { left, right, top, bottom, y, candles, xAt, start, count });
  if (layerOn("show-nodes")) drawVolumeNodes(ctx, snap, { left, right, y, lo, hi });
  if (layerOn("show-gex")) drawGexLines(ctx, snap, { left, right, y, lo, hi, bottom, yTicks });
  if (layerOn("show-vp")) drawProfileRefs(ctx, snap, { left, right, y, lo, hi });
  if (layerOn("show-tpo")) drawTpoRefs(ctx, snap, { left, right, y, lo, hi });

  const i0 = Math.max(0, Math.floor(start) - 1);
  const i1 = Math.min(candles.length - 1, Math.ceil(start + count) + 1);
  const imprintOn = typeof imprintActive === "function" && imprintActive();
  const type = chartTypeId();
  if (imprintOn) {
    const interval = drawImprintLayer(ctx, snap, rawCandles, { ...geom, lo, hi, y, tickSize: imprintTickSize(snap) });
    state.chartGeom.tickInterval = interval;
  } else if (type === "line") {
    ctx.strokeStyle = "#5aa7ff";
    ctx.lineWidth = 1.4;
    ctx.beginPath();
    let started = false;
    for (let i = i0; i <= i1; i++) {
      const x = xAt(i);
      const yy = y(candles[i].close);
      if (!started) { ctx.moveTo(x, yy); started = true; } else ctx.lineTo(x, yy);
    }
    ctx.stroke();
  } else {
    for (let i = i0; i <= i1; i++) {
      const c = candles[i];
      const raw = rawCandles[i] || c;
      const x = xAt(i);
      const up = c.close >= c.open;
      ctx.strokeStyle = up ? "#3dd68c" : "#ff6b7a";
      ctx.fillStyle = up ? "#1f8f5a" : "#a33b48";
      if (type === "ohlc") {
        const bw = Math.max(2, slot * 0.35);
        ctx.beginPath();
        ctx.moveTo(x, y(c.high));
        ctx.lineTo(x, y(c.low));
        ctx.stroke();
        ctx.beginPath();
        ctx.moveTo(x - bw, y(c.open));
        ctx.lineTo(x, y(c.open));
        ctx.moveTo(x, y(c.close));
        ctx.lineTo(x + bw, y(c.close));
        ctx.stroke();
      } else {
        ctx.beginPath();
        ctx.moveTo(x, y(c.high));
        ctx.lineTo(x, y(c.low));
        ctx.stroke();
        const topBody = y(Math.max(c.open, c.close));
        const botBody = y(Math.min(c.open, c.close));
        const bw = Math.max(2, slot * 0.55);
        ctx.fillRect(x - bw / 2, topBody, bw, Math.max(1, botBody - topBody));
      }
      drawFootprintOnCandle(ctx, raw, { x, y, slot, bottom, bw: Math.max(2, slot * 0.55), deltaLabels });
    }
  }

  ctx.save();
  ctx.beginPath();
  ctx.rect(left, top, right - left, bottom - top);
  ctx.clip();
  const ind = indicatorBundle(rawCandles);
  if (ind.sma20) drawIndicatorLines(ctx, state.chartGeom, ind.sma20, "#f5d76e");
  if (ind.ema50) drawIndicatorLines(ctx, state.chartGeom, ind.ema50, "#d28cff");
  if (ind.vwap) {
    drawIndicatorLines(ctx, state.chartGeom, ind.vwap.vwap, "#5aa7ff");
    drawIndicatorLines(ctx, state.chartGeom, ind.vwap.upper1, "rgba(90,167,255,.45)", [4, 4]);
    drawIndicatorLines(ctx, state.chartGeom, ind.vwap.lower1, "rgba(90,167,255,.45)", [4, 4]);
  }
  if (typeof drawUserDrawings === "function") {
    drawUserDrawings(ctx, { ...state.chartGeom, tickSize: snap.volume_profile?.tick_size || 0.25 });
  }
  ctx.restore();

  const visStartTs = candles[Math.max(0, Math.floor(start))].start_ns;
  const visEndIdx = Math.min(candles.length - 1, Math.ceil(start + count) - 1);
  const visEndTs = candles[visEndIdx].start_ns + candleNs();

  const bubbles = [];
  if (layerOn("show-absorption")) {
    drawAbsorptionLayer(ctx, snap, { candles, start: visStartTs, end: visEndTs, xAt, y, right, left, bubbles, slot });
  }
  if (layerOn("show-imb")) drawImbalanceTags(ctx, rawCandles, { i0, i1, xAt, y, slot, left, right, tickSize: snap.volume_profile?.tick_size || 0.25 });
  if (layerOn("show-big") && layerOn("show-bubbles")) {
    (snap.big_trades || []).forEach((trade) => {
      if (trade.ts_event < visStartTs || trade.ts_event > visEndTs) return;
      const idx = candleIndex(rawCandles, trade.ts_event);
      if (idx < 0) return;
      bubbles.push({
        idx,
        price: trade.price,
        size: trade.size,
        side: trade.side === "buy" ? "buy" : "sell",
        minSize: 40,
        maxSize: 80,
        ring: false,
        kind: "big",
        title: `Big trade · ${trade.side}`,
        lines: [`${fmt(trade.price)} · ${trade.size} contracts`, fmtTs(trade.ts_event), trade.aggregated ? "Aggregated prints" : "Single print"],
      });
    });
  }
  if (layerOn("show-bubbles") && bubbles.length) drawClusteredBubbles(ctx, bubbles, { xAt, y, left, right, slot });
  if (layerOn("show-options")) {
    drawOptionsLayer(ctx, snap, { candles, start: visStartTs, end: visEndTs, xAt, y, left, right });
  }
  if (layerOn("show-confluence")) drawConfluenceBadges(ctx, snap, { candles, start: visStartTs, end: visEndTs, xAt, y, left, right });
  flushChartLabels(ctx, { left, right, top, bottom, tickSize: snap.volume_profile?.tick_size || 0.25 });
  ctx.restore();

  if (imprintOn) {
    const interval = state.chartGeom.tickInterval || resolvedTickInterval(snap, lo, hi, bottom - top);
    drawSummaryProfile(ctx, snap, candles, { ...geom, lo, hi, y, tickInterval: interval }, interval);
    drawTotalsTable(ctx, candles, { ...geom, y });
  }

  if (layerOn("show-gex")) drawGexEdgeMarkers(ctx, snap, state.chartGeom);
  updateChartMeta(snap, candles, start, count);
  const volPane = document.getElementById("vol-pane");
  const volOn = document.getElementById("ind-volpane")?.checked;
  if (volPane) volPane.classList.toggle("hidden", !volOn);
  if (volPane && volOn) {
    drawVolumePane(volPane, rawCandles, state.chartGeom);
  }
  renderCrosshairOverlay();
}

function drawCrosshairOverlay(ctx, snap, geom) {
  if (state.view.dragging || state.view.hoverX == null || state.view.hoverY == null) return;
  const candles = geom.candles || snap.candles || [];
  if (!candles.length) return;
  const { left, right, top, bottom, start, slot } = geom;
  const mx = state.view.hoverX;
  const my = state.view.hoverY;
  if (mx < left || mx > right || my < top || my > bottom) return;
  const idx = clamp(Math.round(start + (mx - left) / slot - 0.5), 0, candles.length - 1);
  const candle = candles[idx];
  const x = geom.xAt(idx);
  ctx.save();
  ctx.strokeStyle = "rgba(197,212,230,.7)";
  ctx.setLineDash([4, 4]);
  ctx.beginPath();
  ctx.moveTo(x, top);
  ctx.lineTo(x, bottom);
  ctx.moveTo(left, my);
  ctx.lineTo(right, my);
  ctx.stroke();
  ctx.restore();
  const price = geom.hi - (my - top) / (bottom - top) * (geom.hi - geom.lo);
  drawAxisPill(ctx, fmt(price), (geom.axisX || right + 4), my, "#1f6feb", "#e7eef7", "left");
  const timeLabel = `${fmtDisplayDate(candle.start_ns)} ${fmtDisplayTime(candle.start_ns, true)} ${displayZoneLabel(candle.start_ns)}`;
  const axisY = (geom.h || bottom + 28) - 14;
  drawAxisPill(ctx, timeLabel, x, axisY, "#1f6feb", "#e7eef7", "center");
  const ohlc = $("chart-ohlc");
  if (ohlc) {
    ohlc.replaceChildren();
    const head = document.createElement("b");
    head.textContent = `${fmtDisplayDate(candle.start_ns)} ${fmtDisplayTime(candle.start_ns, true)} ${displayZoneLabel(candle.start_ns)}`;
    ohlc.appendChild(head);
    ohlc.appendChild(document.createTextNode(
      ` · O ${fmt(candle.open)} H ${fmt(candle.high)} L ${fmt(candle.low)} C ${fmt(candle.close)} · Vol ${candle.volume} · Δ ${candle.delta}`,
    ));
  }
}

function drawFootprintOnCandle(ctx, candle, geom) {
  if (!layerOn("show-footprint")) return;
  const { x, y, slot, bottom, bw } = geom;
  if (slot >= 28) {
    const levels = [...footprintLevelsFromRows(candle)].sort((a, b) => b.price - a.price);
    ctx.font = slot >= 46 ? "10px sans-serif" : "9px sans-serif";
    levels.forEach((lvl) => {
      const yy = y(lvl.price);
      const text = `${lvl.bid_volume}×${lvl.ask_volume}`;
      ctx.fillStyle = lvl.buy_imbalance ? "#3dd68c" : lvl.sell_imbalance ? "#ff6b7a" : "#c5d4e6";
      ctx.fillText(text, x - Math.min(bw * 0.9, ctx.measureText(text).width / 2), yy + 3);
    });
    return;
  }
  if (slot >= 7) {
    ctx.fillStyle = candle.delta >= 0 ? "#7ddeb0" : "#f0a0a8";
    ctx.font = "9px sans-serif";
    const label = String(candle.delta);
    const width = ctx.measureText(label).width;
    const yy = Math.min(bottom - 2, y(candle.low) + 11);
    const left = x - width / 2;
    const recent = geom.deltaLabels;
    if (recent.some(prev => left < prev.right + 2 && Math.abs(yy - prev.y) < 10)) return;
    recent.push({ right: left + width, y: yy });
    if (recent.length > 10) recent.shift();
    ctx.fillText(label, left, yy);
  }
}

function buildTimeTicks(candles, geom) {
  const { start, count, slot, left } = geom;
  const i0 = Math.max(0, Math.floor(start));
  const i1 = Math.min(candles.length - 1, Math.ceil(start + count) - 1);
  if (i1 < i0) return [];
  const spanNs = Math.max(candleNs(), candles[i1].start_ns - candles[i0].start_ns + candleNs());
  const pxPerSec = slot / state.barSecs;
  let stepSec = 1800;
  let withSeconds = false;
  if (slot >= 22) {
    stepSec = state.barSecs;
    withSeconds = true;
  } else if (slot >= 12) {
    stepSec = 2 * state.barSecs;
    withSeconds = true;
  } else if (slot >= 6) {
    stepSec = 4 * state.barSecs;
    withSeconds = true;
  } else if (spanNs <= 45 * 60e9) {
    stepSec = 300;
  } else if (spanNs <= 2 * 3600e9) {
    stepSec = 900;
  } else if (spanNs <= 18 * 3600e9) {
    stepSec = 1800;
  } else if (spanNs <= 3 * 86400e9) {
    stepSec = 4 * 3600;
  } else {
    stepSec = 12 * 3600;
  }
  if (pxPerSec * stepSec < 52) {
    const needed = 52 / Math.max(pxPerSec, 1e-9);
    const choices = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 14400, 21600, 43200, 86400];
    stepSec = choices.find((s) => s >= needed) || 86400;
    withSeconds = stepSec < 60 || slot >= 10;
  }

  stepSec = Math.ceil(stepSec / state.barSecs) * state.barSecs;
  const ticks = [];
  let lastLabelX = -Infinity;
  let lastWidth = 0;
  let prevDate = null;
  for (let i = i0; i <= i1; i++) {
    const ts = candles[i].start_ns;
    const parts = displayParts(ts);
    const secOfDay = Number(parts.hour) * 3600 + Number(parts.minute) * 60 + Number(parts.second);
    const dateChanged = prevDate && parts.dateKey !== prevDate;
    prevDate = parts.dateKey;
    const onStep = secOfDay % stepSec < state.barSecs;
    if (!onStep && !dateChanged && i !== i0) continue;
    const x = left + (i - start + 0.5) * slot;
    const zone = displayZoneLabel(ts);
    const showZone = Boolean(dateChanged || ticks.length === 0);
    const label = dateChanged || (i === i0 && ticks.length === 0 && slot < 8)
      ? `${fmtDisplayDate(ts)} ${fmtDisplayTime(ts, withSeconds)}${showZone ? ` ${zone}` : ""}`
      : `${fmtDisplayTime(ts, withSeconds)}${showZone ? ` ${zone}` : ""}`;
    const width = Math.max(36, label.length * 6.4);
    if (x - lastLabelX < (lastWidth + width) / 2 + 10 && !dateChanged) continue;
    ticks.push({ i, x, ts, label, dateChanged: Boolean(dateChanged || (i === i0 && slot < 8)), withSeconds, width });
    lastLabelX = x;
    lastWidth = width;
  }
  const kept = [];
  for (const tick of ticks) {
    const prev = kept.at(-1);
    if (prev && Math.abs(tick.x - prev.x) < (prev.width + tick.width) / 2 + 10) {
      if (tick.dateChanged && !prev.dateChanged) kept[kept.length - 1] = tick;
      continue;
    }
    kept.push(tick);
  }
  return kept;
}

function drawTimescale(ctx, geom, ticks, h) {
  const { left, right, bottom } = geom;
  const axisY = h - (geom.axisH || 28);
  ctx.strokeStyle = "#2a3b50";
  ctx.beginPath();
  ctx.moveTo(left, axisY + 0.5);
  ctx.lineTo(right, axisY + 0.5);
  ctx.stroke();
  ticks.forEach((tick) => {
    ctx.strokeStyle = tick.dateChanged ? "rgba(90,167,255,.35)" : "rgba(34,48,68,.9)";
    ctx.beginPath();
    ctx.moveTo(tick.x, geom.top);
    ctx.lineTo(tick.x, bottom);
    ctx.stroke();
    ctx.font = tick.dateChanged ? "bold 11px sans-serif" : "11px sans-serif";
    ctx.fillStyle = tick.dateChanged ? "#9ad0ff" : "#8ea0b5";
    const tw = ctx.measureText(tick.label).width;
    const tx = clamp(tick.x - tw / 2, left, right - tw);
    ctx.fillText(tick.label, tx, h - 8);
  });
}

function drawAxisPill(ctx, text, x, y, bg, fg, align) {
  ctx.font = "11px sans-serif";
  const tw = ctx.measureText(text).width;
  const padX = 6;
  const w = tw + padX * 2;
  const h = 16;
  let left = align === "center" ? x - w / 2 : x;
  if (align === "center") {
    const geom = state.chartGeom;
    if (geom) left = clamp(left, geom.left, geom.right - w);
  }
  const top = y - h / 2;
  ctx.fillStyle = bg;
  ctx.beginPath();
  if (ctx.roundRect) ctx.roundRect(left, top, w, h, 4);
  else ctx.rect(left, top, w, h);
  ctx.fill();
  ctx.fillStyle = fg;
  ctx.fillText(text, left + padX, y + 4);
}

function updateChartMeta(snap, candles, start, count) {
  const n = candles.length;
  const shown = Math.min(n, Math.round(count));
  $("candle-meta").textContent = `${shown}/${n} bars · delta ${candles.at(-1)?.delta ?? 0}`;
  if (state.view.hoverX == null) {
    const ohlc = $("chart-ohlc");
    if (ohlc) ohlc.textContent = state.view.autoFollow ? "Hover a candle for OHLCV" : "Panned history · Follow jumps to latest";
  }
}

function gexStyle(kind, net) {
  if (kind === "call_wall") return { color: "#3dd68c", width: 1.7, dash: [], alpha: 0.95 };
  if (kind === "put_wall") return { color: "#ff6b7a", width: 1.7, dash: [], alpha: 0.95 };
  if (kind === "gamma_flip") return { color: "#f5d76e", width: 1.5, dash: [6, 4], alpha: 0.95 };
  const positive = (net || 0) >= 0;
  return { color: positive ? "#4fd2c2" : "#ff8aa0", width: 1, dash: [2, 4], alpha: 0.72 };
}

function drawGexLines(ctx, snap, geom) {
  const { left, right, y, lo, hi, yTicks } = geom;
  const levels = gexChartLevels(snap)
    .filter((lvl) => lvl.price >= lo && lvl.price <= hi)
    .sort((a, b) => {
      const rank = (k) => (k === "call_wall" || k === "put_wall" || k === "gamma_flip" ? 0 : 1);
      return rank(a.kind) - rank(b.kind) || b.price - a.price;
    });
  const placed = [];
  const tickYs = yTicks || [];

  levels.forEach((lvl) => {
    const yy = y(lvl.price);
    const style = gexStyle(lvl.kind, lvl.net_gex);
    ctx.save();
    ctx.strokeStyle = style.color;
    ctx.lineWidth = style.width;
    ctx.setLineDash(style.dash);
    ctx.globalAlpha = style.alpha;
    ctx.beginPath();
    ctx.moveTo(left, yy);
    ctx.lineTo(right, yy);
    ctx.stroke();
    ctx.restore();

    const text = lvl.label || `${lvl.kind} · ${fmt(lvl.price, 0)}`;
    addChartLabel("right", yy - 3, lvl.price, style.color, text, text);
    placed.push(yy);
    state.hits.push({
      x: (left + right) / 2, y: yy, r: 8, kind: "gex", wide: true, left, right,
      title: text,
      lines: [`Price ${fmt(lvl.price)}`, lvl.net_gex != null ? `Net ${fmtGex(lvl.net_gex)}` : "Zero-gamma regime line"],
    });
  });

  if (state.hoverStrike != null && state.hoverStrike >= lo && state.hoverStrike <= hi) {
    const yy = y(state.hoverStrike);
    ctx.save();
    ctx.strokeStyle = "#f5d76e";
    ctx.setLineDash([2, 3]);
    ctx.beginPath();
    ctx.moveTo(left, yy);
    ctx.lineTo(right, yy);
    ctx.stroke();
    ctx.restore();
  }
}

function drawGexEdgeMarkers(ctx, snap, geom) {
  const { left, lo, hi, bottom } = geom;
  const above = [];
  const below = [];
  keyGexLevels(snap).filter((lvl) => lvl.price < lo || lvl.price > hi).forEach((lvl) => {
    (lvl.price > hi ? above : below).push(lvl);
  });
  above.sort((a, b) => a.price - b.price);
  below.sort((a, b) => b.price - a.price);
  const drawStack = (levels, startY, step) => {
    levels.forEach((lvl, i) => {
      const yy = startY + i * step;
      const up = lvl.price > hi;
      const style = gexStyle(lvl.kind, lvl.net_gex);
      const text = `${lvl.label} ${up ? "↑" : "↓"}`;
      ctx.font = "10px sans-serif";
      const tw = ctx.measureText(text).width;
      // Choose the edge with fewer candles under the marker.
      const rightX = Math.max(left + 6, geom.right - tw - 6);
      const cost = x => {
        let n = 0;
        const first = Math.max(0, Math.floor(geom.start + (x - left) / geom.slot));
        const end = Math.min(geom.candles.length, first + Math.ceil(tw / geom.slot) + 2);
        for (let j = first; j < end; j++) {
          const c = geom.candles[j];
          if (geom.y(c.high) - 10 < yy && geom.y(c.low) + 18 > yy - 10) n++;
        }
        return n;
      };
      const tx = cost(left + 6) > cost(rightX) ? rightX : left + 6;
      ctx.fillStyle = "rgba(13,20,28,.9)";
      ctx.fillRect(tx - 3, yy - 10, tw + 6, 13);
      ctx.fillStyle = style.color;
      ctx.fillText(text, tx, yy);
    });
  };
  drawStack(above, 12, 16);
  drawStack(below, bottom - 6 - Math.max(0, below.length - 1) * 16, 16);
}

function drawProfileRefs(ctx, snap, geom) {
  const vp = snap.volume_profile;
  if (!vp) return;
  const marks = [
    [vp.poc, "#f5d76e", `POC ${fmt(vp.poc)}`],
    [vp.vah, "#5aa7ff", `VAH ${fmt(vp.vah)}`],
    [vp.val, "#5aa7ff", `VAL ${fmt(vp.val)}`],
  ];
  marks.forEach(([px, color, label]) => {
    if (!Number.isFinite(px) || px < geom.lo || px > geom.hi) return;
    const yy = geom.y(px);
    ctx.save();
    ctx.strokeStyle = color;
    ctx.globalAlpha = 0.55;
    ctx.setLineDash([1, 3]);
    ctx.beginPath();
    ctx.moveTo(geom.left, yy);
    ctx.lineTo(geom.right, yy);
    ctx.stroke();
    ctx.restore();
    addChartLabel("left", yy - 3, px, color, label.split(" ")[0], label);
  });
}

function drawTpoRefs(ctx, snap, geom) {
  const tpo = snap.tpo;
  if (!tpo) return;
  [[tpo.ib_high, "IBH"], [tpo.ib_low, "IBL"], [tpo.poc, "TPO POC"]].forEach(([px, label]) => {
    if (px < geom.lo || px > geom.hi) return;
    const yy = geom.y(px);
    ctx.save();
    ctx.strokeStyle = "#9ad0ff";
    ctx.globalAlpha = 0.4;
    ctx.setLineDash([8, 5]);
    ctx.beginPath();
    ctx.moveTo(geom.left, yy);
    ctx.lineTo(geom.right, yy);
    ctx.stroke();
    ctx.restore();
    addChartLabel("left", yy + 11, px, "#9ad0ff", label, `${label} ${fmt(px)}`);
  });
}

function drawSessionMap(ctx, snap, geom) {
  const session = snap.session || {};
  const lines = [
    ["PDH", session.pdh, "#f0b429"],
    ["PDL", session.pdl, "#f0b429"],
    ["PDC", session.pdc, "#d0b36a"],
    ["ONH", session.onh, "#9ad0ff"],
    ["ONL", session.onl, "#9ad0ff"],
    ["PD POC", session.pd_poc, "#f5d76e"],
    ["PD VAH", session.pd_vah, "#c9b36a"],
    ["PD VAL", session.pd_val, "#c9b36a"],
    ["VWAP", session.vwap, "#7ddeb0"],
  ];
  if (session.ny_open_start_ns && session.ny_open_end_ns && geom.candles?.length) {
    const i0 = candleIndex(geom.candles, session.ny_open_start_ns);
    const i1 = candleIndex(geom.candles, session.ny_open_end_ns);
    if (i0 >= 0 && i1 >= 0) {
      const x1 = geom.xAt(Math.min(i0, i1));
      const x2 = geom.xAt(Math.max(i0, i1));
      ctx.fillStyle = "rgba(90,167,255,.06)";
      ctx.fillRect(Math.min(x1, x2), geom.top, Math.abs(x2 - x1), geom.bottom - geom.top);
    }
  }
  lines.forEach(([label, px, color]) => {
    if (px == null || !Number.isFinite(px)) return;
    if (geom.y(px) < geom.top || geom.y(px) > geom.bottom) return;
    const yy = geom.y(px);
    ctx.strokeStyle = color;
    ctx.globalAlpha = 0.55;
    ctx.setLineDash([4, 4]);
    ctx.beginPath();
    ctx.moveTo(geom.left, yy);
    ctx.lineTo(geom.right, yy);
    ctx.stroke();
    ctx.setLineDash([]);
    ctx.globalAlpha = 1;
    addChartLabel("left", yy - 3, px, color, label, `${label} ${fmt(px)}`);
  });
}

function drawVolumeNodes(ctx, snap, geom) {
  (snap.hvn || []).slice(0, 4).forEach((node) => {
    const y1 = geom.y(node.high);
    const y2 = geom.y(node.low);
    ctx.fillStyle = "rgba(240,180,41,.12)";
    ctx.fillRect(geom.left, Math.min(y1, y2), geom.right - geom.left, Math.max(2, Math.abs(y2 - y1)));
    addChartLabel("right", geom.y(node.price) - 2, node.price, "#f0b429", "HVN", `HVN ${fmt(node.price)}`);
  });
  (snap.old_hvn || []).slice(0, 2).forEach((node) => {
    const yy = geom.y(node.price);
    ctx.strokeStyle = "rgba(240,180,41,.55)";
    ctx.setLineDash([2, 3]);
    ctx.beginPath();
    ctx.moveTo(geom.left, yy);
    ctx.lineTo(geom.right, yy);
    ctx.stroke();
    ctx.setLineDash([]);
    addChartLabel("right", yy - 3, node.price, "#d0b36a", "OLD HVN", `OLD HVN ${fmt(node.price)}`);
  });
  (snap.lvn || []).forEach((node) => {
    const y1 = geom.y(node.high);
    const y2 = geom.y(node.low);
    ctx.fillStyle = "rgba(142,160,181,.08)";
    ctx.fillRect(geom.left, Math.min(y1, y2), geom.right - geom.left, Math.max(1, Math.abs(y2 - y1)));
  });
}

function drawImbalanceTags(ctx, candles, geom) {
  if (geom.slot < 18) return;
  const tick = candles[0]?.footprint?.tick_size || geom.tickSize || 0.25;
  ctx.font = "9px sans-serif";
  for (let i = geom.i0; i <= geom.i1; i++) {
    const candle = candles[i];
    if (!candle) continue;
    const levels = footprintLevelsFromRows(candle);
    const byPrice = new Map(levels.map((lvl) => [lvl.price, lvl]));
    let best = null;
    levels.forEach((lvl) => {
      if (!lvl.buy_imbalance && !lvl.sell_imbalance) return;
      const vol = (lvl.bid_volume || 0) + (lvl.ask_volume || 0);
      const neighbor = lvl.buy_imbalance
        ? byPrice.get(Number((lvl.price - tick).toFixed(4)))
        : byPrice.get(Number((lvl.price + tick).toFixed(4)));
      const denom = lvl.buy_imbalance
        ? Math.max(1, neighbor?.bid_volume || 1)
        : Math.max(1, neighbor?.ask_volume || 1);
      const numer = lvl.buy_imbalance ? lvl.ask_volume : lvl.bid_volume;
      const ratio = numer / denom;
      if (!best || ratio > best.ratio) best = { lvl, ratio, vol };
    });
    if (!best || best.ratio < 3) continue;
    const x = geom.xAt(i);
    if (x < geom.left || x > geom.right) continue;
    const yy = geom.y(best.lvl.price);
    const text = `${best.ratio.toFixed(0)}x | ${best.vol}`;
    ctx.fillStyle = best.lvl.buy_imbalance ? "#7ddeb0" : "#ff8aa0";
    ctx.fillText(text, x + 4, yy);
    (candle.footprint?.stacked_buy || []).concat(candle.footprint?.stacked_sell || []).forEach((band) => {
      const top = geom.y(Math.max(band[0], band[1]));
      const bot = geom.y(Math.min(band[0], band[1]));
      ctx.fillStyle = "rgba(125,222,176,.08)";
      ctx.fillRect(x - geom.slot * 0.3, top, geom.slot * 0.6, Math.max(2, bot - top));
    });
  }
}

function drawConfluenceBadges(ctx, snap, geom) {
  (snap.confluence || []).forEach((hit) => {
    if (hit.ts_event < geom.start || hit.ts_event > geom.end) return;
    const idx = candleIndex(geom.candles, hit.ts_event);
    if (idx < 0) return;
    const x = geom.xAt(idx);
    const yy = geom.y(hit.price);
    ctx.strokeStyle = "#f5d76e";
    ctx.lineWidth = 2;
    ctx.beginPath();
    ctx.arc(x, yy, 11, 0, Math.PI * 2);
    ctx.stroke();
    ctx.fillStyle = "#f5d76e";
    ctx.font = "9px sans-serif";
    ctx.fillText(hit.level, x + 12, yy - 8);
  });
}

function drawAbsorptionLayer(ctx, snap, geom) {
  const { candles, start, end, xAt, y, right, left, bubbles } = geom;
  const linked = snap.sweep_absorptions || [];


  linked.forEach((ev) => {
    const zoneStart = ev.zone_start_ns ?? ev.sweep_ts;
    if ((ev.zone_end_ns ?? Infinity) < start || zoneStart > end) return;
    const idx = candleIndex(candles, Math.max(start, zoneStart));
    if (idx < 0) return;
    const x = Math.max(left, xAt(idx));
    const yy = y(ev.price);
    const buyer = ev.absorbed_side === "buyer";
    const color = buyer ? "#3dd68c" : "#ff6b7a";
    const zoneEndTs = ev.mitigated && ev.zone_end_ns ? ev.zone_end_ns : candles.at(-1).start_ns + candleNs();
    const endIdx = Math.max(idx, candleIndex(candles, Math.min(zoneEndTs, end)));
    const x2 = Math.min(right, zoneEndTs >= end ? right : xAt(Math.max(idx, endIdx)));
    ctx.fillStyle = buyer ? "rgba(61,214,140,.10)" : "rgba(255,107,122,.10)";
    ctx.fillRect(x, yy - 5, Math.max(8, x2 - x), 10);
    ctx.strokeStyle = color;
    ctx.globalAlpha = 0.45;
    ctx.beginPath();
    ctx.moveTo(x, yy);
    ctx.lineTo(Math.min(right, x2), yy);
    ctx.stroke();
    ctx.globalAlpha = 1;
    if (bubbles && ev.ts_event >= start && ev.ts_event <= end) {
      bubbles.push({
        idx: candleIndex(candles, ev.ts_event),
        price: ev.price,
        size: ev.absorbed_contracts,
        side: buyer ? "buy" : "sell",
        minSize: 20,
        maxSize: 60,
        ring: true,
        kind: "sweep-absorb",
        title: `${buyer ? "Buyer" : "Seller"} absorption`,
        lines: [
          `Swept ${fmt(ev.start_price)} → ${fmt(ev.end_price)} · ${ev.levels_swept} levels`,
          `Absorbed ${ev.absorbed_contracts} contracts · ${ev.aggressor} aggressor`,
          `${ev.mode}${ev.reloaded ? " · reload" : ""}${ev.iceberg ? " · iceberg" : ""}`,
          `${fmtTs(ev.sweep_ts)} → ${fmtTs(ev.ts_event)}${ev.mitigated ? " · mitigated" : " · zone active"}`,
        ],
      });
    }
  });

  (snap.absorptions || []).forEach((ev) => {
    if (ev.from_sweep) return;
    if (ev.ts_event < start || ev.ts_event > end) return;
    const idx = candleIndex(candles, ev.ts_event);
    if (idx < 0) return;
    const x = xAt(idx);
    if (x < left - 8 || x > right + 8) return;
    const yy = y(ev.price);
    const buyer = ev.aggressor === "sell";
    const color = buyer ? "#3dd68c" : "#ff6b7a";
    if (bubbles) {
      bubbles.push({
        idx,
        price: ev.price,
        size: ev.aggressive_volume,
        side: buyer ? "buy" : "sell",
        minSize: 25,
        maxSize: 60,
        ring: true,
        kind: "absorb",
        title: `${buyer ? "Buyer" : "Seller"} absorption`,
        lines: [
          `${fmt(ev.price)} · ${ev.aggressive_volume} contracts`,
          `${ev.mode}${ev.reloaded ? " · reload" : ""}${ev.iceberg ? " · iceberg" : ""}`,
          fmtTs(ev.ts_event),
        ],
      });
    }
  });
}

function isNotablePrint(p) {
  return Boolean(p.notable || p.block || p.sweep || (p.premium || 0) >= 25000);
}

function visibleOptionPrints(snap, start, end) {
  const inWindow = (snap.options_flow || []).filter((p) => p.ts_event >= start && p.ts_event <= end);
  if (inWindow.length <= 160) return inWindow;
  const notable = inWindow.filter(isNotablePrint);
  const regular = inWindow.filter((p) => !isNotablePrint(p)).sort((a, b) => (b.premium || 0) - (a.premium || 0));
  return [...notable, ...regular.slice(0, Math.max(24, 160 - notable.length))];
}

function drawOptionsLayer(ctx, snap, geom) {
  const { candles, start, end, xAt, y, left, right } = geom;
  const prints = visibleOptionPrints(snap, start, end);
  prints.forEach((p) => {
    const px = p.underlying_price ?? nearestCandleClose(candles, p.ts_event) ?? snap.last_price;
    if (px == null) return;
    const idx = candleIndex(candles, p.ts_event);
    if (idx < 0) return;
    const x = xAt(idx);
    if (x < left - 10 || x > right + 10) return;
    const yy = y(px);
    const isCall = p.kind === "call";
    const notable = isNotablePrint(p);
    const bullish = (isCall && p.aggressor === "buy") || (!isCall && p.aggressor === "sell");
    const scale = notable ? 1 : 0.62;
    ctx.save();
    ctx.translate(x, yy);
    ctx.globalAlpha = notable ? 1 : 0.78;
    ctx.fillStyle = isCall ? "#4fd2c2" : "#d28cff";
    ctx.strokeStyle = bullish ? "#3dd68c" : "#ff6b7a";
    ctx.lineWidth = notable ? 1.6 : 1.1;
    ctx.beginPath();
    if (isCall) {
      ctx.moveTo(0, -7 * scale);
      ctx.lineTo(6 * scale, 5 * scale);
      ctx.lineTo(-6 * scale, 5 * scale);
    } else {
      ctx.moveTo(0, 7 * scale);
      ctx.lineTo(6 * scale, -5 * scale);
      ctx.lineTo(-6 * scale, -5 * scale);
    }
    ctx.closePath();
    ctx.fill();
    ctx.stroke();
    if (p.sweep || p.block) {
      ctx.strokeStyle = "#f5d76e";
      ctx.strokeRect(-8, -8, 16, 16);
    }
    ctx.restore();
    const cp = isCall ? "C" : "P";
    state.hits.push({
      x, y: yy, r: notable ? 10 : 7, kind: "option", strike: p.strike,
      title: `${p.symbol} · ${p.sweep ? "sweep" : p.block ? "block" : "print"}`,
      lines: [
        `${fmt(p.strike, 0)}${cp} · ${fmtExpiry(p.expiration_ns)} · ${p.size} lots`,
        `${p.aggressor} · ${p.classification} · prem ${fmt(p.premium, 0)}`,
        `Underlying ${fmt(px)} · ${fmtDisplayDate(p.ts_event)} ${fmtDisplayTime(p.ts_event, true)} ${displayZoneLabel(p.ts_event)}`,
      ],
    });
  });
}

function hitAt(mx, my) {
  let best = null;
  let bestDist = Infinity;
  for (const hit of state.hits) {
    if (hit.wide) continue;
    const d = Math.hypot(mx - hit.x, my - hit.y);
    if (d <= hit.r && d < bestDist) {
      best = hit;
      bestDist = d;
    }
  }
  if (best) return best;
  for (const hit of state.hits) {
    if (hit.wide && mx >= hit.left && mx <= hit.right && Math.abs(my - hit.y) <= 5) return hit;
  }
  return null;
}

function canvasPoint(ev) {
  const canvas = $("chart");
  const rect = canvas.getBoundingClientRect();
  return { mx: ev.clientX - rect.left, my: ev.clientY - rect.top, rect };
}

function onChartMove(ev) {
  const tip = $("chart-tooltip");
  if (!state.snapshot || !state.chartGeom) return;
  const { mx, my, rect } = canvasPoint(ev);
  state.view.hoverX = mx;
  state.view.hoverY = my;
  if (state.view.dragging) {
    tip.classList.add("hidden");
    return;
  }
  const hit = hitAt(mx, my);
  const nextStrike = hit?.kind === "option" ? hit.strike : null;
  const strikeChanged = nextStrike !== state.hoverStrike;
  state.hoverStrike = nextStrike;
  if (strikeChanged) scheduleDraw();
  else scheduleCrosshairDraw();
  if (!hit) {
    tip.classList.add("hidden");
    return;
  }
  tip.classList.remove("hidden");
  const title = document.createElement("b");
  title.textContent = hit.title;
  tip.replaceChildren(title, ...hit.lines.map(line => {
    const node = document.createElement("div");
    node.textContent = line;
    return node;
  }));
  const left = Math.min(rect.width - 220, Math.max(8, mx + 12));
  const top = Math.min(rect.height - 90, Math.max(8, my + 12));
  tip.style.left = `${left}px`;
  tip.style.top = `${top}px`;
}

function zoomAt(mx, factor) {
  const candles = state.snapshot?.candles || [];
  const geom = state.chartGeom;
  if (!candles.length || !geom) return;
  const n = candles.length;
  const minCount = Math.min(MIN_VISIBLE_BARS, n);
  const oldCount = visibleCount(candles);
  const nextCount = clamp(oldCount * factor, minCount, n);
  const frac = clamp((mx - geom.left) / Math.max(1, geom.right - geom.left), 0, 1);
  const idxAtCursor = state.view.start + frac * oldCount;
  const keepFollow = state.view.autoFollow && frac >= 0.92;
  state.view.count = nextCount;
  state.view.start = idxAtCursor - frac * nextCount;
  syncFollowFromStart(candles);
  if (keepFollow) {
    state.view.autoFollow = true;
    state.view.start = Math.max(0, n - nextCount);
    state.view.startNs = candles[Math.floor(state.view.start)]?.start_ns ?? null;
    updateFollowButton();
  }
  scheduleDraw();
}

function currentYSpan() {
  const geom = state.chartGeom;
  if (!geom) return 1;
  return Math.max(geom.hi - geom.lo, 1e-6);
}

function panPriceByPixels(dy) {
  const geom = state.chartGeom;
  if (!geom || !state.snapshot) return;
  const span = currentYSpan();
  const shift = (-dy / Math.max(1, geom.bottom - geom.top)) * span;
  state.view.yAuto = false;
  state.view.yLo = geom.lo + shift;
  state.view.yHi = geom.hi + shift;
  const autoY = $("zoom-autoy");
  if (autoY) autoY.classList.remove("active");
  scheduleDraw();
}

function panBars(bars) {
  const geom = state.chartGeom;
  if (!geom) return;
  panTimeByPixels(bars * (geom.slot || 12));
}

function panTimeByPixels(dx) {
  const geom = state.chartGeom;
  const candles = state.snapshot?.candles || [];
  if (!geom || !candles.length) return;
  const slot = geom.slot || 1;
  state.view.start = state.view.start - dx / slot;
  syncFollowFromStart(candles);
  scheduleDraw();
}

function syncScrollLockUi() {
  const btn = $("scroll-lock");
  if (btn) {
    btn.classList.toggle("active", state.scrollLock);
    btn.setAttribute("aria-pressed", state.scrollLock ? "true" : "false");
  }
  const chart = $("chart");
  if (chart) chart.style.touchAction = state.scrollLock ? "auto" : "none";
}

function syncInvertScrollUi() {
  const btn = $("invert-scroll");
  if (!btn) return;
  btn.classList.toggle("active", state.invertScroll);
  btn.setAttribute("aria-pressed", state.invertScroll ? "true" : "false");
}

function loadInvertScroll() {
  try {
    state.invertScroll = localStorage.getItem("flowline.invertScroll") === "1";
  } catch {
    state.invertScroll = false;
  }
  syncInvertScrollUi();
}

function onChartWheel(ev) {
  if (state.scrollLock || !state.snapshot) return;
  ev.preventDefault();
  const { mx } = canvasPoint(ev);
  // Default is the opposite of the previous inverted mapping. Invert Scroll flips it.
  const dir = state.invertScroll ? -1 : 1;
  const deltaX = dir * ev.deltaX;
  const deltaY = dir * ev.deltaY;
  if (ev.shiftKey || ev.altKey) {
    panPriceByPixels(deltaY);
    return;
  }
  if (Math.abs(deltaX) > Math.abs(deltaY) && Math.abs(deltaX) > 0.5) {
    panTimeByPixels(-deltaX);
    if (Math.abs(deltaY) > 0.5) panPriceByPixels(deltaY);
    return;
  }
  if (Math.abs(deltaX) > 0.5 && Math.abs(deltaY) > 0.5) {
    panTimeByPixels(-deltaX);
    panPriceByPixels(deltaY);
    return;
  }
  const pinch = ev.ctrlKey || ev.metaKey;
  const intensity = pinch ? 0.01 : 0.0018;
  const factor = Math.exp(deltaY * intensity);
  zoomAt(mx, factor);
}

function onPointerDown(ev) {
  if (!state.chartGeom || state.scrollLock) return;
  if (typeof handleDrawingPointer === "function" && handleDrawingPointer(ev, state.chartGeom, "down")) return;
  const canvas = $("chart");
  canvas.setPointerCapture?.(ev.pointerId);
  state.view.pointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
  if (state.view.pointers.size === 2) {
    const pts = [...state.view.pointers.values()];
    state.view.pinchDist = Math.hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y);
    state.view.pinchCount = visibleCount(state.snapshot?.candles || []);
    state.view.dragging = true;
    state.view.dragMode = "pinch";
    $("chart-tooltip").classList.add("hidden");
    return;
  }
  const { mx, my } = canvasPoint(ev);
  const geom = state.chartGeom;
  state.view.dragging = true;
  state.view.moved = false;
  state.view.dragOriginX = mx;
  state.view.dragOriginY = my;
  state.view.dragStart = state.view.start;
  state.view.dragYLo = geom.lo;
  state.view.dragYHi = geom.hi;
  state.view.dragMode = mx >= (geom.axisX ? geom.axisX - 8 : geom.right) ? "y" : "pan";
  canvas.style.cursor = state.view.dragMode === "y" ? "ns-resize" : "grabbing";
  $("chart-tooltip").classList.add("hidden");
  scheduleCrosshairDraw();
}

function onPointerMove(ev) {
  if (state.view.pointers.has(ev.pointerId)) {
    state.view.pointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
  }
  if (state.view.dragMode === "pinch" && state.view.pointers.size === 2) {
    const pts = [...state.view.pointers.values()];
    const dist = Math.hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y);
    if (state.view.pinchDist > 8 && dist > 8) {
      const candles = state.snapshot?.candles || [];
      const geom = state.chartGeom;
      const rect = $("chart").getBoundingClientRect();
      const midX = ((pts[0].x + pts[1].x) / 2) - rect.left;
      const factor = state.view.pinchDist / dist;
      const n = candles.length;
      const minCount = Math.min(MIN_VISIBLE_BARS, n);
      const nextCount = clamp(state.view.pinchCount * factor, minCount, n);
      const oldCount = visibleCount(candles);
      const frac = clamp((midX - geom.left) / Math.max(1, geom.right - geom.left), 0, 1);
      const idxAtCursor = state.view.start + frac * oldCount;
      state.view.count = nextCount;
      state.view.start = idxAtCursor - frac * nextCount;
      syncFollowFromStart(candles);
      scheduleDraw();
    }
    return;
  }
  if (typeof chartFeat !== "undefined" && chartFeat.drag && handleDrawingPointer(ev, state.chartGeom, "move")) return;
  if (!state.view.dragging || !state.chartGeom || !state.snapshot) {
    onChartMove(ev);
    return;
  }
  const { mx, my } = canvasPoint(ev);
  const dx = mx - state.view.dragOriginX;
  const dy = my - state.view.dragOriginY;
  if (Math.hypot(dx, dy) > 3) state.view.moved = true;
  const candles = state.snapshot.candles || [];
  if (state.view.dragMode === "y") {
    const span = state.view.dragYHi - state.view.dragYLo;
    const scale = Math.exp(dy / 180);
    const mid = (state.view.dragYLo + state.view.dragYHi) / 2;
    const nextSpan = Math.max(span * 0.08, span * scale);
    state.view.yAuto = false;
    state.view.yLo = mid - nextSpan / 2;
    state.view.yHi = mid + nextSpan / 2;
    scheduleDraw();
    return;
  }
  const slot = state.chartGeom.slot || 1;
  state.view.start = state.view.dragStart - dx / slot;
  if (Math.abs(dy) > 0) {
    const span = state.view.dragYHi - state.view.dragYLo;
    // TradingView grab-hand: drag down (dy > 0) moves the grabbed candle down,
    // which raises yLo/yHi so higher prices come into view.
    const shift = (dy / Math.max(1, state.chartGeom.bottom - state.chartGeom.top)) * span;
    state.view.yAuto = false;
    state.view.yLo = state.view.dragYLo + shift;
    state.view.yHi = state.view.dragYHi + shift;
    const autoY = $("zoom-autoy");
    if (autoY) autoY.classList.remove("active");
  }
  syncFollowFromStart(candles);
  scheduleDraw();
}

function onPointerUp(ev) {
  if (typeof chartFeat !== "undefined" && chartFeat.drag && state.chartGeom) {
    handleDrawingPointer(ev, state.chartGeom, "up");
  }
  state.view.pointers.delete(ev.pointerId);
  if (state.view.pointers.size < 2 && state.view.dragMode === "pinch") {
    state.view.dragging = false;
    state.view.dragMode = null;
  }
  if (state.view.pointers.size === 0) {
    state.view.dragging = false;
    state.view.dragMode = null;
    $("chart").style.cursor = "crosshair";
    scheduleCrosshairDraw();
  }
}

function onChartDblClick(ev) {
  if (!state.chartGeom) return;
  const { mx } = canvasPoint(ev);
  if (mx >= (state.chartGeom.axisX ? state.chartGeom.axisX - 8 : state.chartGeom.right)) {
    resetPriceScale();
    if (state.snapshot) scheduleDraw();
    return;
  }
  resetChartView();
}

function drawProfile(snap) {
  const canvas = $("vp");
  const { ctx, w, h } = prepareCanvas(canvas, chartHeight());
  const levels = snap.volume_profile?.levels || [];
  if (!levels.length || !(snap.candles || []).length) return;
  const prices = levels.map((l) => l.price);
  const lo = prices.reduce((m, px) => Math.min(m, px), Infinity);
  const hi = prices.reduce((m, px) => Math.max(m, px), -Infinity);
  const top = 12, bottom = h - 24;
  const y = (px) => top + (hi - px) / Math.max(hi - lo, 1e-9) * (bottom - top);
  const bins = 84;
  const span = Math.max(hi - lo, snap.volume_profile.tick_size || 0.25);
  const bucket = Array.from({ length: bins }, () => ({ buy: 0, sell: 0 }));
  levels.forEach((lvl) => {
    const idx = Math.min(bins - 1, Math.max(0, Math.floor((lvl.price - lo) / span * bins)));
    bucket[idx].buy += lvl.buy_volume;
    bucket[idx].sell += lvl.sell_volume;
  });
  const maxVol = bucket.reduce((m, b) => Math.max(m, b.buy + b.sell), 1);
  const barH = Math.max(2, (bottom - top) / bins - 1);
  const left = 72;
  bucket.forEach((b, i) => {
    if (b.buy + b.sell === 0) return;
    const price = lo + (i + 0.5) / bins * span;
    const yy = y(price);
    const buyW = (b.buy / maxVol) * Math.max(20, w - left - 8);
    const sellW = (b.sell / maxVol) * Math.max(20, w - left - 8);
    const inVa = price <= snap.volume_profile.vah && price >= snap.volume_profile.val;
    ctx.globalAlpha = inVa ? 1 : 0.5;
    ctx.fillStyle = "#1f8f5a";
    ctx.fillRect(left, yy - barH / 2, buyW, barH);
    ctx.fillStyle = "#a33b48";
    ctx.fillRect(left + buyW, yy - barH / 2, sellW, barH);
    ctx.globalAlpha = 1;
  });

  const marks = [
    [snap.volume_profile.poc, "#f5d76e", "POC"],
    [snap.volume_profile.vah, "#5aa7ff", "VAH"],
    [snap.volume_profile.val, "#5aa7ff", "VAL"],
  ];
  ctx.font = "10px sans-serif";
  for (let i = 0; i <= 4; i++) {
    const px = lo + (hi - lo) * i / 4;
    ctx.fillStyle = "#8ea0b5";
    ctx.fillText(fmt(px), 4, y(px) + 3);
  }
  marks.forEach(([px, color, label]) => {
    if (px < lo || px > hi) return;
    const yy = y(px);
    ctx.strokeStyle = color;
    ctx.beginPath();
    ctx.moveTo(left - 2, yy);
    ctx.lineTo(w - 4, yy);
    ctx.stroke();
    const text = `${label} ${fmt(px)}`;
    const tw = ctx.measureText(text).width;
    const tx = Math.max(left, w - tw - 8);
    ctx.fillStyle = "#0d141c";
    ctx.fillRect(tx - 3, yy - 12, tw + 6, 14);
    ctx.fillStyle = color;
    ctx.fillText(text, tx, yy - 2);
  });
}

function drawTpo(snap) {
  const canvas = $("tpo");
  const tpo = snap.tpo;
  if (!tpo) {
    $("tpo-meta").textContent = "";
    delete $("tpo-pane").dataset.session;
    const { ctx } = prepareCanvas(canvas, 280);
    ctx.fillStyle = "#8ea0b5";
    ctx.font = "13px sans-serif";
    ctx.fillText("No RTH TPO session in the current window.", 16, 28);
    return;
  }
  const ib = tpo.ib_low == null ? "unavailable" : `${fmt(tpo.ib_low)}–${fmt(tpo.ib_high)}${tpo.ib_complete ? "" : " (partial)"}`;
  $("tpo-meta").textContent = `${tpo.session_date} · IB ${ib} · POC ${fmt(tpo.poc)} · VA ${fmt(tpo.val)}–${fmt(tpo.vah)}`;
  const levels = tpo.levels.slice().reverse();
  const row = 18;
  const cssH = Math.max(280, 16 + levels.length * row);
  const { ctx, w } = prepareCanvas(canvas, cssH);
  let pocY = 8;
  levels.forEach((lvl, i) => {
    const y = 8 + i * row;
    const isPoc = Math.abs(lvl.price - tpo.poc) < 1e-9;
    if (isPoc) pocY = y;
    if (lvl.price >= tpo.val && lvl.price <= tpo.vah) {
      ctx.fillStyle = "#152433";
      ctx.fillRect(0, y - 2, w, row);
    }
    if (tpo.ib_low != null && lvl.price >= tpo.ib_low && lvl.price <= tpo.ib_high) {
      ctx.fillStyle = "#1b3348";
      ctx.fillRect(0, y - 2, 78, row);
    }
    ctx.fillStyle = isPoc ? "#f5d76e" : "#c5d4e6";
    ctx.font = "12px sans-serif";
    ctx.fillText(fmt(lvl.price), 8, y + 12);
    ctx.fillStyle = tpo.ib_low != null && lvl.price >= tpo.ib_low && lvl.price <= tpo.ib_high ? "#9ad0ff" : "#d5deea";
    ctx.fillText(lvl.letters, 92, y + 12);
    ctx.fillStyle = "#8ea0b5";
    ctx.fillText(String(lvl.count), 92 + lvl.letters.length * 8 + 12, y + 12);
  });
  const pane = $("tpo-pane");
  const key = snap.root + tpo.session_date;
  if (pane.dataset.session === key) return;
  pane.dataset.session = key;
  requestAnimationFrame(() => {
    pane.scrollTop = Math.max(0, pocY - 90);
  });
}

function latestFootprintCandle(snap) {
  const candles = snap.candles || [];
  for (let i = candles.length - 1; i >= 0; i--) {
    const candle = candles[i];
    if ((candle.trade_count || 0) > 0 || footprintRows(candle).length) return candle;
  }
  return candles.at(-1) || null;
}

function renderFootprint(snap) {
  const candle = latestFootprintCandle(snap);
  const host = $("footprint");
  host.parentElement.querySelector(".footprint-head").style.display = layerOn("show-footprint") ? "" : "none";
  host.style.display = layerOn("show-footprint") ? "" : "none";
  if (!candle) {
    host.innerHTML = "";
    return;
  }
  const fp = candle.footprint || { rows: [] };
  $("fp-meta").textContent = `delta ${candle.delta} · buy ${candle.buy_volume} · sell ${candle.sell_volume}` +
    (fp.unfinished_high ? " · unfinished high" : "") +
    (fp.unfinished_low ? " · unfinished low" : "");
  const levels = footprintLevelsFromRows(candle).sort((a, b) => b.price - a.price);
  replaceHostChildren(host);
  if (!levels.length) {
    const empty = document.createElement("div");
    empty.className = "fp-cell";
    const span = document.createElement("span");
    span.textContent = "No trades in the latest candle";
    empty.appendChild(span);
    host.appendChild(empty);
    return;
  }
  levels.forEach((lvl) => {
    const cell = document.createElement("div");
    cell.className = `fp-cell ${lvl.buy_imbalance ? "buy" : lvl.sell_imbalance ? "sell" : ""}`;
    const b = document.createElement("b");
    b.textContent = fmt(lvl.price);
    const span = document.createElement("span");
    const tag = lvl.buy_imbalance ? "buy imb" : lvl.sell_imbalance ? "sell imb" : (lvl.high_volume_node ? "HVN" : "");
    span.textContent = `${lvl.bid_volume} × ${lvl.ask_volume} · Δ ${lvl.delta}${tag ? " · " + tag : ""}`;
    cell.append(b, span);
    host.appendChild(cell);
  });
}

function sideClass(side) {
  return side === "buy" ? "buy" : side === "sell" ? "sell" : "";
}

function replaceHostChildren(host, ...nodes) {
  if (host.replaceChildren) host.replaceChildren(...nodes);
  else {
    host.innerHTML = "";
    nodes.forEach((n) => host.appendChild(typeof n === "string" ? document.createTextNode(n) : n));
  }
}

function renderFeedRows(host, rows, emptyText) {
  replaceHostChildren(host);
  if (!rows.length) {
    const row = document.createElement("div");
    row.className = "row";
    row.append(document.createElement("span"), Object.assign(document.createElement("span"), { textContent: emptyText }), document.createElement("span"));
    host.appendChild(row);
    return;
  }
  rows.forEach((cells) => {
    const row = document.createElement("div");
    row.className = "row";
    cells.forEach((cell, i) => {
      const span = document.createElement("span");
      if (cell.cls) span.className = cell.cls;
      span.textContent = cell.text;
      row.appendChild(span);
    });
    host.appendChild(row);
  });
}

function renderFeeds(snap) {
  const sweeps = (snap.sweeps || []).slice(-40).reverse().map((s) => ([
    { text: fmtTs(s.ts_event) },
    { text: `${s.direction} ${fmt(s.start_price)} → ${fmt(s.end_price)} · ${s.levels_swept} lvls`, cls: sideClass(s.direction) },
    { text: String(s.total_size) },
  ]));
  renderFeedRows($("sweeps"), sweeps, "No sweeps yet");

  const linked = (snap.sweep_absorptions || []).slice(-20).reverse().map((s) => ([
    { text: fmtTs(s.ts_event) },
    { text: `sweep absorbed @ ${fmt(s.price)} · ${s.levels_swept} lvls · ${s.absorbed_contracts}${s.mitigated ? " · mitigated" : ""}`, cls: s.absorbed_side === "buyer" ? "buy" : "sell" },
    { text: s.absorbed_side },
  ]));
  const clusters = (snap.absorptions || []).filter((s) => !s.from_sweep).slice(-20).reverse().map((s) => ([
    { text: fmtTs(s.ts_event) },
    { text: `${s.mode} @ ${fmt(s.price)} · ${s.aggressive_volume}${s.iceberg ? " · iceberg" : ""}${s.reloaded ? " · reload" : ""}`, cls: sideClass(s.aggressor) },
    { text: s.aggressor },
  ]));
  renderFeedRows($("absorptions"), [...linked, ...clusters], "No absorption yet");

  const big = (snap.big_trades || []).slice(-40).reverse().map((s) => ([
    { text: fmtTs(s.ts_event) },
    { text: `${s.side} ${fmt(s.price)}${s.aggregated ? " · agg" : ""}`, cls: sideClass(s.side) },
    { text: String(s.size) },
  ]));
  renderFeedRows($("big-trades"), big, "No big trades yet");
}

function renderOptions(snap) {
  const rows = (snap.options_flow || []).slice(-80).reverse().map(p => {
    const row = document.createElement("div");
    row.className = "row";
    const cells = [fmtTs(p.ts_event), `${p.symbol} ${p.kind} ${fmt(p.strike, 0)} @ ${fmt(p.price)} · ${p.classification}${p.sweep ? " · sweep" : ""}${p.block ? " · block" : ""}`, "prem " + fmt(p.premium, 0)];
    cells.forEach((s, i) => {
      const cell = document.createElement("span");
      if (i === 1) cell.className = sideClass(p.aggressor);
      cell.textContent = s;
      row.append(cell);
    });
    return row;
  });
  const tape = $("options-tape");
  if (!rows.length) {
    replaceHostChildren(tape, document.createTextNode("No option prints"));
    return;
  }
  replaceHostChildren(tape, ...rows);
}

function renderGex(snap) {
  const gex = snap.gex || {};
  $("gex-total").textContent = fmt(gex.total_net_gex, 0);
  $("gex-flip").textContent = fmt(gex.zero_gamma);
  $("gex-call").textContent = fmt(gex.call_wall);
  $("gex-put").textContent = fmt(gex.put_wall);
  $("gex-note").textContent = gex.assumption || "";
  const canvas = $("gex");
  const { ctx, w, h } = prepareCanvas(canvas, 280);
  const strikes = gex.strikes || [];
  if (!strikes.length) return;
  const maxAbs = strikes.reduce((m, s) => Math.max(m, Math.abs(s.net_gex)), 1);
  const slot = (w - 40) / strikes.length;
  const mid = h / 2;
  const labelEvery = slot < 22 ? 4 : slot < 36 ? 2 : 1;
  strikes.forEach((s, i) => {
    const x = 20 + i * slot;
    const bh = (Math.abs(s.net_gex) / maxAbs) * (h / 2 - 24);
    ctx.fillStyle = s.net_gex >= 0 ? "#3dd68c" : "#ff6b7a";
    if (s.net_gex >= 0) ctx.fillRect(x, mid - bh, Math.max(4, slot - 4), bh);
    else ctx.fillRect(x, mid, Math.max(4, slot - 4), bh);
    if (i % labelEvery === 0) {
      ctx.fillStyle = "#8ea0b5";
      ctx.font = "10px sans-serif";
      ctx.fillText(String(Math.round(s.strike)), x, h - 6);
    }
  });
  ctx.strokeStyle = "#5aa7ff";
  ctx.beginPath(); ctx.moveTo(0, mid); ctx.lineTo(w, mid); ctx.stroke();
}

function advanceSample(snap, stepIndex) {
  const tick = snap.volume_profile?.tick_size || 0.25;
  const pattern = [1, 1, 0, -1, 1, -1, -1, 0, 1, 1, -1, 1];
  const dir = pattern[stepIndex % pattern.length];
  const price = Number((snap.last_price + dir * tick).toFixed(2));
  const buy = dir >= 0;
  snap.last_price = price;
  snap.cvd += buy ? 1 : -1;
  const candle = snap.candles.at(-1);
  if (!candle) return snap;
  snap.last_ts = Math.max(candle.start_ns, snap.last_ts || 0) + 400e6;
  const bucket = Math.floor(snap.last_ts / 15e9) * 15e9;
  if (bucket > candle.start_ns) {
    snap.candles.push({
      start_ns: bucket,
      open: price,
      high: price,
      low: price,
      close: price,
      volume: 1,
      buy_volume: buy ? 1 : 0,
      sell_volume: buy ? 0 : 1,
      delta: buy ? 1 : -1,
      min_delta: buy ? 0 : -1,
      max_delta: buy ? 1 : 0,
      trade_count: 1,
      cvd: snap.cvd,
      footprint: { tick_size: tick, rows: [[price, buy ? 0 : 1, buy ? 1 : 0]] },
    });
    if (snap.candles.length > 45000) snap.candles.shift();
  } else {
    candle.close = price;
    candle.high = Math.max(candle.high, price);
    candle.low = Math.min(candle.low, price);
    candle.volume += 1;
    candle.trade_count += 1;
    if (buy) candle.buy_volume += 1;
    else candle.sell_volume += 1;
    candle.delta = candle.buy_volume - candle.sell_volume;
    candle.min_delta = Math.min(candle.min_delta ?? 0, candle.delta);
    candle.max_delta = Math.max(candle.max_delta ?? 0, candle.delta);
    candle.cvd = snap.cvd;
    mergeFootprint(candle, { footprint: { rows: [[price, buy ? 0 : 1, buy ? 1 : 0]] } });
  }
  finishFootprint(snap.candles.at(-1));
  const symbol = snap.symbols?.find(s => s.root === snap.root);
  if (symbol) Object.assign(symbol, { last_price: price, cvd: snap.cvd });
  return snap;
}

function stopStaticLive() {
  if (staticLiveTimer) clearInterval(staticLiveTimer);
  staticLiveTimer = null;
}

function startStaticLive() {
  stopStaticLive();
  staticLiveTimer = setInterval(() => {
    if (!state.staticMode || state.mode !== "live") return;
    if (state.historyLoadInFlight || state.liveSnap?.root !== state.symbol) return;
    const previousStart = state.liveSnap.candles.at(-1)?.start_ns ?? 0;
    const snap = advanceSample(state.liveSnap, ++state.liveStep);
    const width = (state.barSecs || BASE_BAR_SECS) * 1e9;
    const changedFrom = Math.floor(previousStart / width) * width;
    applySnapshot(snap, staticNote(), { changedFrom });
  }, 400);
}

let desiredMode = null;
async function setMode(mode) {
  desiredMode = mode;
  if (modePending) return;
  modePending = true;
  try {
    while (desiredMode) {
      const next = desiredMode;
      desiredMode = null;
      const seq = ++snapshotSeq;
      state.historyLoadInFlight = false;
      if (!state.staticMode) {
        const body = await readJson("/api/mode", {
          method: "POST", headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ mode: next, symbol: state.symbol }),
        });
        if (seq !== snapshotSeq && !desiredMode) return;
        state.mode = body.mode || next;
        if (body.snapshot) acceptEnvelope(body, body.snapshot);
      } else {
        state.liveSnap = null;
        state.liveStep = 0;
        state.mode = next;
        if (next === "live") startStaticLive();
        else stopStaticLive();
      }
      if (typeof refreshOrderflowOnSymbolChange === "function") refreshOrderflowOnSymbolChange();
      if (state.staticMode || !state.snapshot) await loadHistory(state.range);
    }
  } catch (err) {
    setLoading(false);
    $("banner").textContent = `Mode change failed. ${err}`;
  } finally {
    modePending = false;
    if (!state.staticMode) requestStream();
  }
}

function connectWs() {
  if (state.staticMode || liveSocket) return;
  const proto = location.protocol === "https:" ? "wss" : "ws";
  const ws = new WebSocket(`${proto}://${location.host}/api/ws`);
  liveSocket = ws;
  ws.onopen = () => {
    if (liveSocket !== ws) return;
    state.wsOpen = true;
    state.wsSeq = 0;
    state.wsBackoffMs = 1500;
    state.generation = 0;
    requestStream();
  };
  ws.onmessage = (ev) => {
    if (ws !== liveSocket || state.staticMode || state.historyLoadInFlight || modePending) return;
    let msg;
    try { msg = JSON.parse(ev.data); } catch { return; }
    if (msg.symbol !== state.symbol || msg.range !== state.range ||
        msg.native_bar_secs !== nativeBarSecs() || msg.generation < state.generation ||
        (msg.seq != null && msg.seq <= state.wsSeq)) return;
    if (msg.type === "delta") {
      if (state.streamReady) applyDelta(msg);
      return;
    }
    if (msg.type !== "snapshot") return;
    if (!msg.data) {
      state.streamReady = false;
      setLoading(msg.loading, msg.error || progressMessage(msg));
      return;
    }
    if (msg.data.root !== state.symbol) return;
    if (acceptEnvelope(msg, msg.data)) {
      snapshotSeq++;
      state.wsSeq = msg.seq;
      state.streamReady = true;
      wsResyncUntil = 0;
    }
  };
  ws.onclose = () => {
    if (liveSocket !== ws) return;
    state.streamReady = false;
    state.wsOpen = false;
    wsResyncUntil = 0;
    liveSocket = null;
    if (!state.staticMode) {
      state.wsBackoffMs = Math.min(15000, (state.wsBackoffMs || 1500) * 2);
      setTimeout(connectWs, state.wsBackoffMs);
    }
  };
  ws.onerror = () => ws.close();
}

function redraw() {
  const snap = state.baseSnapshot || state.snapshot;
  if (snap) applySnapshot(snap, $("banner").textContent, { forcePanels: true });
}

function refreshPanelsIfVisible() {
  if (document.hidden) return;
  const snap = state.snapshot;
  if (!snap) return;
  if (layerOn("show-vp")) drawProfile(snap);
  if (layerOn("show-tpo")) drawTpo(snap);
  renderFeeds(snap);
  renderOptions(snap);
  renderGex(snap);
  renderFootprint(snap);
  if (typeof chartFeat !== "undefined" && chartFeat.orderflowOpen && typeof pollOrderflow === "function") {
    pollOrderflow(state.symbol, state.staticMode, snap);
  }
  scheduleDraw();
}

function syncRangeUi() {
  document.querySelectorAll(".range-switch button").forEach((btn) => {
    const custom = btn.dataset.range === "custom";
    btn.classList.toggle("active", custom ? !RANGE_HOURS[state.range] : btn.dataset.range === state.range);
  });
}

function bindCustomInput(input, apply) {
  if (!input) return;
  let committed = null;
  input.addEventListener("input", () => { committed = null; });
  input.addEventListener("keydown", (ev) => {
    if (ev.key !== "Enter") return;
    committed = input.value;
    apply(input.value);
  });
  input.addEventListener("change", () => {
    if (committed !== input.value) apply(input.value);
    committed = null;
  });
}

$("symbol").onchange = async (e) => {
  snapshotSeq += 1;
  state.symbol = e.target.value;
  state.chartGeom = null;
  releaseSnapshotMemory();
  if (typeof loadDrawings === "function") loadDrawings(state.symbol);
  chartFeat.drag = null;
  chartFeat.selectedId = null;
  if (typeof loadAlerts === "function") loadAlerts(state.symbol);
  if (typeof refreshOrderflowOnSymbolChange === "function") refreshOrderflowOnSymbolChange();
  bumpDataRevision();
  syncHeaderMini();
  state.liveSnap = null;
  state.liveStep = 0;
  state.view = defaultView();
  resetPriceScale();
  await loadHistory(state.range);
  if (typeof ensureImprintViewport === "function") ensureImprintViewport();
  if (state.snapshot) scheduleDraw();
  if (state.staticMode && state.mode === "live") startStaticLive();
};
setInterval(() => {
  if (!state.staticMode && !state.streamReady && !(state.mode === "historical" && state.snapshot && !state.loading)) {
    loadHistory(state.range, false, true);
  }
}, 1000);
setInterval(() => {
  if (state.mode !== "live") return;
  if (state.lastLiveAgeMs != null) state.lastLiveAgeMs += 250;
  setText("source", liveStatusText());
}, 250);
$("mode-hist").onclick = () => setMode("historical");
$("mode-live").onclick = () => setMode("live");
["show-footprint", "show-absorption", "show-options", "show-gex", "show-big", "show-vp", "show-tpo", "show-bubbles", "show-imb", "show-nodes", "show-session", "show-confluence"].forEach((id) => {
  const el = $(id);
  if (!el) return;
  try {
    const stored = localStorage.getItem(`flowline.${id}`);
    if (stored === "0") el.checked = false;
    if (stored === "1") el.checked = true;
  } catch {}
  el.onchange = () => {
    try { localStorage.setItem(`flowline.${id}`, el.checked ? "1" : "0"); } catch {}
    redraw();
  };
});
$("zoom-in").onclick = () => {
  const geom = state.chartGeom;
  if (!geom) return;
  const anchor = state.view.autoFollow ? geom.right - 8 : (geom.left + geom.right) / 2;
  zoomAt(anchor, 0.7);
};
$("zoom-out").onclick = () => {
  const geom = state.chartGeom;
  if (!geom) return;
  const anchor = state.view.autoFollow ? geom.right - 8 : (geom.left + geom.right) / 2;
  zoomAt(anchor, 1.4);
};
$("zoom-reset").onclick = () => resetChartView();
$("zoom-follow").onclick = () => followLatest();
$("zoom-autoy").onclick = () => {
  resetPriceScale();
  if (state.snapshot) scheduleDraw();
};
$("pan-up").onclick = () => panPriceByPixels(-48);
$("pan-down").onclick = () => panPriceByPixels(48);
if ($("scroll-lock")) {
  $("scroll-lock").onclick = () => {
    state.scrollLock = !state.scrollLock;
    syncScrollLockUi();
  };
  syncScrollLockUi();
}
loadInvertScroll();
loadHeaderCollapsed();
if ($("header-collapse")) {
  $("header-collapse").onclick = () => setHeaderCollapsed(true);
}
if ($("header-expand")) {
  $("header-expand").onclick = () => setHeaderCollapsed(false);
}
if ($("invert-scroll")) {
  $("invert-scroll").onclick = () => {
    state.invertScroll = !state.invertScroll;
    try { localStorage.setItem("flowline.invertScroll", state.invertScroll ? "1" : "0"); } catch {}
    syncInvertScrollUi();
  };
}

document.querySelectorAll(".range-switch button").forEach((btn) => {
  btn.onclick = () => {
    if (btn.dataset.range === "custom") {
      const input = $("range-custom-input");
      if (input) {
        input.focus();
        if (input.value) applyCustomRange(input.value);
      }
      return;
    }
    loadHistory(btn.dataset.range);
  };
});
function applyCustomRange(value) {
  const hours = parseLookbackHours(value);
  if (!hours) {
    $("banner").textContent = "Enter a lookback such as 2h, 12h, 36h, 2d, or 5d.";
    return;
  }
  loadHistory(lookbackLabel(hours));
}

bindCustomInput($("range-custom-input"), applyCustomRange);
async function applyBarSecs(secs) {
  const next = parseBarSecs(secs);
  if (!next) {
    $("banner").textContent = "Enter a bar size such as 5s, 45s, 2m, 10m, or 1h.";
    return;
  }
  if (state.staticMode && nativeBarSecs(next) !== BASE_BAR_SECS) {
    $("banner").textContent = "Static samples support multiples of 15 seconds. Run Flowline for other widths.";
    syncTimeframeUi();
    return;
  }
  const prevNative = nativeBarSecs();
  if (nativeBarSecs(next) !== prevNative) rememberView();
  state.barSecs = next;
  persistPrefs();
  syncTimeframeUi();
  state.view = defaultView();
  if (nativeBarSecs() !== prevNative || nativeBarSecs() !== (state.nativeBarSecs || BASE_BAR_SECS)) {
    await loadHistory(state.range);
  } else if (state.baseSnapshot) {
    applySnapshot(state.baseSnapshot, $("banner").textContent, { forcePanels: true });
  }
}
if ($("bar-tf")) {
  $("bar-tf").onchange = () => {
    const custom = $("bar-tf-custom");
    if ($("bar-tf").value === "custom") {
      custom?.classList.remove("hidden");
      custom?.focus();
      return;
    }
    custom?.classList.add("hidden");
    applyBarSecs($("bar-tf").value);
  };
}
bindCustomInput($("bar-tf-custom"), applyBarSecs);
if ($("cache-toggle")) {
  $("cache-toggle").onclick = async () => {
    const next = !state.cacheEnabled;
    const body = await readJson("/api/cache", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ enabled: next }),
    });
    state.cacheEnabled = body.enabled;
    if (!body.enabled) clearCachedSnapshots();
    updateCacheUi({ cache_enabled: body.enabled });
  };
}
if ($("cache-refresh")) {
  $("cache-refresh").onclick = () => loadHistory(state.range, true);
}
$("chart").addEventListener("wheel", onChartWheel, { passive: false });
$("chart").addEventListener("pointerdown", onPointerDown);
$("chart").addEventListener("pointermove", onPointerMove);
$("chart").addEventListener("pointerup", onPointerUp);
$("chart").addEventListener("pointercancel", onPointerUp);
$("chart").addEventListener("dblclick", onChartDblClick);
$("chart").addEventListener("mouseleave", () => {
  $("chart-tooltip").classList.add("hidden");
  state.view.hoverX = null;
  state.view.hoverY = null;
  if (state.hoverStrike != null) state.hoverStrike = null;
  const overlay = $("chart-overlay");
  if (overlay) {
    const ctx = overlay.getContext("2d");
    ctx?.clearRect(0, 0, overlay.width, overlay.height);
  }
  const ohlc = $("chart-ohlc");
  if (ohlc) ohlc.textContent = state.view.autoFollow ? "Hover a candle for OHLCV" : "Panned history · Follow jumps to latest";
  if (state.snapshot) scheduleDraw();
});
document.querySelectorAll(".tab").forEach((btn) => {
  btn.onclick = () => {
    document.querySelectorAll(".tab").forEach((b) => b.classList.remove("active"));
    btn.classList.add("active");
    document.querySelectorAll(".tab-body").forEach((el) => el.classList.add("hidden"));
    $(`tab-${btn.dataset.tab}`).classList.remove("hidden");
    if (btn.dataset.tab === "gex" && state.snapshot) renderGex(state.snapshot);
  };
});

let resizeTimer = null;
window.addEventListener("resize", () => {
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => {
    if (!state.headerCollapsed) {
      const topbar = document.querySelector(".topbar");
      state.headerExpandedPx = topbar ? topbar.getBoundingClientRect().height : 0;
    } else {
      state.headerExpandedPx = measureExpandedHeaderHeight();
    }
    updateHeaderReclaim();
    redraw();
  }, 120);
});

if (typeof bindImprintControls === "function") bindImprintControls();
loadPrefs();
if ($("tz-toggle")) {
  const syncTz = () => {
    $("tz-toggle").textContent = state.displayTz === "local" ? "Local" : "ET";
  };
  syncTz();
  $("tz-toggle").onclick = () => {
    state.displayTz = state.displayTz === "local" ? "et" : "local";
    try { localStorage.setItem("flowline.displayTz", state.displayTz); } catch {}
    syncTz();
    refreshPanelsIfVisible();
  };
}
syncTimeframeUi();
syncRangeUi();
if ($("symbol")) $("symbol").value = state.symbol;

detectBackend()
  .then(() => {
    if (state.staticMode) {
      if (nativeBarSecs() !== BASE_BAR_SECS) state.barSecs = BASE_BAR_SECS;
      state.cacheEnabled = false;
      updateCacheUi();
      $("cache-toggle").disabled = true;
      $("cache-refresh").disabled = true;
    }
    return loadHistory(state.range);
  })
  .then(() => {
    if (state.staticMode && state.mode === "live") startStaticLive();
    else if (!state.staticMode) connectWs();
  })
  .catch((err) => { $("banner").textContent = String(err); });
if (typeof initChartFeatures === "function") initChartFeatures(state.symbol);
window.state = state;
