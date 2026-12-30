/* UI features: drawings, alerts, orderflow panel, workspaces */
"use strict";

const chartFeat = {
  tool: "pan",
  drawings: [],
  selectedId: null,
  drag: null,
  alerts: [],
  workspaces: {},
  orderflowOpen: false,
  orderflowTimer: null,
  orderflowInFlight: false,
  orderflowToken: 0,
  orderflowSymbol: null,
  displayCandleCache: null,
  helpOpen: false,
};

function appState() {
  return typeof state !== "undefined" ? state : null;
}

function drawingsStorageKey(symbol) {
  return `flowline.drawings.${symbol || "NQ"}`;
}

function loadDrawings(symbol) {
  const sym = symbol || appState()?.symbol || "NQ";
  try {
    const raw = JSON.parse(localStorage.getItem(drawingsStorageKey(sym)) || "[]");
    chartFeat.drawings = Array.isArray(raw) ? raw.map(validateDrawing).filter(Boolean) : [];
  } catch {
    chartFeat.drawings = [];
  }
}

function saveDrawings(symbol, remember = true) {
  const sym = symbol || appState()?.symbol || "NQ";
  try {
    if (remember) {
      const previous = localStorage.getItem(drawingsStorageKey(sym)) || "[]";
      const next = JSON.stringify(chartFeat.drawings.slice(-120));
      if (previous !== next) {
        chartFeat.drawingUndo ||= [];
        chartFeat.drawingUndo.push({ symbol: sym, previous });
        if (chartFeat.drawingUndo.length > 30) chartFeat.drawingUndo.shift();
      }
    }
    localStorage.setItem(drawingsStorageKey(sym), JSON.stringify(chartFeat.drawings.slice(-120)));
  } catch {}
}

function undoDrawingChange() {
  const sym = appState()?.symbol || "NQ";
  const stack = chartFeat.drawingUndo || [];
  let index = -1;
  for (let i = stack.length - 1; i >= 0; i--) {
    if (stack[i].symbol === sym) {
      index = i;
      break;
    }
  }
  if (index < 0) return;
  const [entry] = stack.splice(index, 1);
  try {
    const previous = JSON.parse(entry.previous);
    chartFeat.drawings = Array.isArray(previous) ? previous.map(validateDrawing).filter(Boolean) : [];
  } catch {
    chartFeat.drawings = [];
  }
  chartFeat.selectedId = null;
  chartFeat.drag = null;
  saveDrawings(sym, false);
  if (typeof scheduleDraw === "function") scheduleDraw();
}

function alertsStorageKey() {
  return "flowline.alerts.v2";
}

function loadAlerts(symbol) {
  const sym = symbol || appState()?.symbol || "NQ";
  try {
    const raw = JSON.parse(localStorage.getItem(alertsStorageKey()) || "[]");
    const all = Array.isArray(raw) ? raw.map(validateAlert).filter(Boolean) : [];
    chartFeat.alerts = all.filter((a) => a.symbol === sym);
    chartFeat.otherAlerts = all.filter((a) => a.symbol !== sym);
  } catch {
    chartFeat.alerts = [];
    chartFeat.otherAlerts = [];
  }
  renderAlertsList();
}

const ALERT_LIMIT = 200;

function persistAlerts(allAlerts) {
  try {
    localStorage.setItem(alertsStorageKey(), JSON.stringify(allAlerts.slice(0, ALERT_LIMIT)));
  } catch {}
}

function loadAllAlertsFromStorage() {
  try {
    const raw = JSON.parse(localStorage.getItem(alertsStorageKey()) || "[]");
    return Array.isArray(raw) ? raw.map(validateAlert).filter(Boolean) : [];
  } catch {
    return [];
  }
}

function saveAlertsForSymbol(symbol, symbolAlerts) {
  const sym = symbol || appState()?.symbol || "NQ";
  const rest = loadAllAlertsFromStorage().filter((a) => a.symbol !== sym);
  persistAlerts(rest.concat(symbolAlerts));
}

function renderAlertsList() {
  const host = document.getElementById("alert-list");
  if (!host) return;
  host.replaceChildren();
  chartFeat.alerts.forEach((a) => {
    const row = document.createElement("div");
    row.className = "alert-row";
    const label = document.createElement("span");
    label.textContent = `${a.fired ? "✓ " : ""}${a.type}${a.level != null ? ` @ ${a.level}` : ""}`;
    const del = document.createElement("button");
    del.type = "button";
    del.textContent = "×";
    del.title = "Remove alert";
    del.onclick = () => {
      chartFeat.alerts = chartFeat.alerts.filter((x) => x.id !== a.id);
      saveAlertsForSymbol(a.symbol, chartFeat.alerts);
      renderAlertsList();
    };
    row.append(label, del);
    host.appendChild(row);
  });
}

function workspacesStorageKey() {
  return "flowline.workspaces";
}

function layerToggleIds() {
  return [
    "show-footprint", "show-absorption", "show-options", "show-gex", "show-big",
    "show-vp", "show-tpo", "show-bubbles", "show-imb", "show-nodes", "show-session", "show-confluence",
  ];
}

function collectLayerState() {
  const layers = {};
  layerToggleIds().forEach((id) => {
    const el = document.getElementById(id);
    if (el) layers[id] = el.checked;
  });
  return layers;
}

function applyLayerState(layers) {
  layerToggleIds().forEach((id) => {
    if (layers[id] === undefined) return;
    const el = document.getElementById(id);
    if (!el) return;
    el.checked = !!layers[id];
    try { localStorage.setItem(`flowline.${id}`, el.checked ? "1" : "0"); } catch {}
  });
  if (typeof redraw === "function") redraw();
}

function invalidateChartCaches(changedFrom = null) {
  for (const cache of [chartFeat.indicatorCache, chartFeat.displayCandleCache]) {
    if (!cache) continue;
    cache.dirty = true;
    if (changedFrom == null) cache.full = true;
    else cache.changedFrom = Math.min(cache.changedFrom ?? Infinity, changedFrom);
  }
}

function releaseChartCaches() {
  chartFeat.indicatorCache = null;
  chartFeat.displayCandleCache = null;
}

function seriesCacheContext(cache, candles, key, previousField = null) {
  const st = appState();
  const n = candles?.length || 0;
  const resume = !!(
    cache && st && !cache.full && cache.key === key &&
    cache.base === st.baseSnapshot &&
    cache.length > 0 && n >= cache.length &&
    cache.first === candles[0]?.start_ns &&
    cache.index < cache.length &&
    candles[cache.index]?.start_ns === cache.checkpointTs &&
    (cache.changedFrom == null || cache.changedFrom >= cache.checkpointTs)
  );
  return {
    resume,
    index: resume ? cache.index : 0,
    previous: resume ? (previousField ? cache[previousField] : cache.data) : null,
    saved: resume ? cache.saved : {},
    savedNext: {},
    saveAt: Math.max(0, n - 8),
  };
}

function seriesCacheEntry(ctx, candles, key) {
  return {
    key,
    dirty: false,
    full: false,
    changedFrom: Infinity,
    base: appState()?.baseSnapshot || null,
    length: candles?.length || 0,
    first: candles?.[0]?.start_ns,
    index: ctx.saveAt,
    checkpointTs: candles?.[ctx.saveAt]?.start_ns,
    saved: ctx.savedNext,
  };
}

function loadWorkspacesMap() {
  try {
    const parsed = JSON.parse(localStorage.getItem(workspacesStorageKey()) || "{}");
    chartFeat.workspaces = parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
  } catch {
    chartFeat.workspaces = {};
  }
  refreshWorkspaceSelector();
}

function saveWorkspacesMap() {
  try {
    localStorage.setItem(workspacesStorageKey(), JSON.stringify(chartFeat.workspaces));
  } catch {}
  refreshWorkspaceSelector();
}

function refreshWorkspaceSelector() {
  const sel = document.getElementById("ws-select");
  if (!sel) return;
  const cur = sel.value;
  sel.replaceChildren();
  Object.keys(chartFeat.workspaces).sort().forEach((name) => {
    const opt = document.createElement("option");
    opt.value = name;
    opt.textContent = name;
    sel.appendChild(opt);
  });
  if (cur && chartFeat.workspaces[cur]) sel.value = cur;
}

function pushNotification(text) {
  const host = document.getElementById("flow-notify");
  if (!host) return;
  const node = document.createElement("div");
  node.className = "flow-notify-item";
  node.textContent = text;
  host.appendChild(node);
  setTimeout(() => node.remove(), 8000);
}

function geomTsPrice(geom, mx, my) {
  const { top, bottom, lo, hi, candles, barNs } = geom;
  const ts = tsFromGeomX(geom, mx);
  const price = hi - (my - top) / (bottom - top) * (hi - lo);
  const idx = candleIndexForTs(candles, ts, barNs);
  return { ts, price, idx };
}

function displayCandlesCached(rawCandles, chartType) {
  if (chartType !== "heikin") return rawCandles || [];
  const st = appState();
  const key = `${chartType}|${st?.barSecs ?? 0}|${st?.range ?? ""}`;
  const prev = chartFeat.displayCandleCache;
  if (prev && !prev.dirty && prev.key === key) return prev.candles;
  const ctx = seriesCacheContext(prev, rawCandles, key, "candles");
  const candles = transformDisplayCandles(rawCandles, chartType, ctx);
  chartFeat.displayCandleCache = { ...seriesCacheEntry(ctx, rawCandles, key), candles };
  return candles;
}

function indicatorBundleCached(candles, flags) {
  const prev = chartFeat.indicatorCache;
  if (prev && !prev.dirty && prev.key === flags) return prev.data;
  const ctx = seriesCacheContext(prev, candles, flags);
  const data = {
    sma20: document.getElementById("ind-sma")?.checked ? computeSma(candles, 20, ctx) : null,
    ema50: document.getElementById("ind-ema")?.checked ? computeEma(candles, 50, ctx) : null,
    vwap: document.getElementById("ind-vwap")?.checked ? computeSessionVwap(candles, ctx) : null,
  };
  chartFeat.indicatorCache = { ...seriesCacheEntry(ctx, candles, flags), data };
  return data;
}

function hitTestDrawing(geom, mx, my) {
  const tol = 6;
  for (let i = chartFeat.drawings.length - 1; i >= 0; i--) {
    const d = chartFeat.drawings[i];
    if (d.type === "hline") {
      const yy = geom.y(d.p0);
      if (Math.abs(my - yy) <= tol && mx >= geom.left && mx <= geom.right) return d.id;
    } else if (d.type === "trend" || d.type === "measure") {
      const x0 = xFromGeomTs(geom, d.t0);
      const y0 = geom.y(d.p0);
      const x1 = xFromGeomTs(geom, d.t1);
      const y1 = geom.y(d.p1);
      const dist = pointSegDist(mx, my, x0, y0, x1, y1);
      if (dist <= tol) return d.id;
    } else if (d.type === "rect") {
      const x0 = xFromGeomTs(geom, Math.min(d.t0, d.t1));
      const x1 = xFromGeomTs(geom, Math.max(d.t0, d.t1));
      const yTop = geom.y(Math.max(d.p0, d.p1));
      const yBot = geom.y(Math.min(d.p0, d.p1));
      if (mx >= Math.min(x0, x1) && mx <= Math.max(x0, x1) && my >= yTop && my <= yBot) return d.id;
    } else if (d.type === "fib") {
      const x0 = xFromGeomTs(geom, Math.min(d.t0, d.t1));
      const x1 = xFromGeomTs(geom, Math.max(d.t0, d.t1));
      const yTop = geom.y(Math.max(d.p0, d.p1));
      const yBot = geom.y(Math.min(d.p0, d.p1));
      if (mx >= Math.min(x0, x1) && mx <= Math.max(x0, x1) && my >= yTop && my <= yBot) return d.id;
    }
  }
  return null;
}

function pointSegDist(px, py, x0, y0, x1, y1) {
  const dx = x1 - x0;
  const dy = y1 - y0;
  if (dx === 0 && dy === 0) return Math.hypot(px - x0, py - y0);
  const t = Math.max(0, Math.min(1, ((px - x0) * dx + (py - y0) * dy) / (dx * dx + dy * dy)));
  return Math.hypot(px - (x0 + t * dx), py - (y0 + t * dy));
}

function drawUserDrawings(ctx, geom) {
  const { left, right, y } = geom;
  const preview = chartFeat.drag
    ? [{
      id: "preview",
      type: chartFeat.drag.type,
      t0: chartFeat.drag.ts,
      p0: chartFeat.drag.price,
      t1: chartFeat.drag.t1,
      p1: chartFeat.drag.p1,
      color: "#5aa7ff",
    }]
    : [];
  [...chartFeat.drawings, ...preview].forEach((d) => {
    const sel = d.id === chartFeat.selectedId;
    ctx.save();
    ctx.strokeStyle = d.color;
    ctx.lineWidth = sel ? 2.4 : 1.2;
    ctx.setLineDash(d.type === "hline" ? [6, 4] : []);
    if (d.type === "hline") {
      const yy = y(d.p0);
      ctx.beginPath();
      ctx.moveTo(left, yy);
      ctx.lineTo(right, yy);
      ctx.stroke();
    } else if (d.type === "trend" || d.type === "measure") {
      const x0 = xFromGeomTs(geom, d.t0);
      const x1 = xFromGeomTs(geom, d.t1);
      const y0 = y(d.p0);
      const y1 = y(d.p1);
      ctx.beginPath();
      ctx.moveTo(x0, y0);
      ctx.lineTo(x1, y1);
      ctx.stroke();
      if (d.type === "measure") {
        const bars = Math.abs(d.t1 - d.t0) / geom.barNs;
        const ticks = Math.abs(d.p1 - d.p0) / (geom.tickSize || 0.25);
        ctx.fillStyle = "#c5d4e6";
        ctx.font = "10px sans-serif";
        ctx.fillText(`${bars.toFixed(1)} bars · ${ticks.toFixed(0)} ticks`, (x0 + x1) / 2 + 4, (y0 + y1) / 2 - 4);
      }
    } else if (d.type === "rect") {
      const x0 = xFromGeomTs(geom, Math.min(d.t0, d.t1));
      const x1 = xFromGeomTs(geom, Math.max(d.t0, d.t1));
      const y0 = y(Math.max(d.p0, d.p1));
      const y1 = y(Math.min(d.p0, d.p1));
      ctx.fillStyle = d.color + "22";
      ctx.fillRect(x0, y0, x1 - x0, y1 - y0);
      ctx.strokeRect(x0, y0, x1 - x0, y1 - y0);
    } else if (d.type === "fib") {
      const hi = Math.max(d.p0, d.p1);
      const lo = Math.min(d.p0, d.p1);
      const levels = [0, 0.236, 0.382, 0.5, 0.618, 0.786, 1];
      const x0 = xFromGeomTs(geom, d.t0);
      const x1 = xFromGeomTs(geom, d.t1);
      levels.forEach((lv) => {
        const px = hi - (hi - lo) * lv;
        const yy = y(px);
        ctx.globalAlpha = 0.85;
        ctx.beginPath();
        ctx.moveTo(Math.min(x0, x1), yy);
        ctx.lineTo(Math.max(x0, x1), yy);
        ctx.stroke();
        ctx.fillStyle = "#8ea0b5";
        ctx.font = "9px sans-serif";
        ctx.fillText(`${(lv * 100).toFixed(1)}% ${px.toFixed(2)}`, Math.max(x0, x1) + 4, yy + 3);
      });
    }
    ctx.restore();
  });
}

function drawIndicatorLines(ctx, geom, series, color, dash = []) {
  const { start, count, xAt, y } = geom;
  ctx.save();
  ctx.strokeStyle = color;
  ctx.lineWidth = 1.2;
  ctx.setLineDash(dash);
  let started = false;
  const i0 = Math.max(0, Math.floor(start));
  const i1 = Math.min(series.length - 1, Math.ceil(start + count));
  ctx.beginPath();
  for (let i = i0; i <= i1; i++) {
    const v = series[i];
    if (v == null || !Number.isFinite(v)) {
      started = false;
      continue;
    }
    const x = xAt(i);
    const yy = y(v);
    if (!started) {
      ctx.moveTo(x, yy);
      started = true;
    } else ctx.lineTo(x, yy);
  }
  ctx.stroke();
  ctx.restore();
}

const volPaneSurface = new WeakMap();

function drawVolumePane(canvas, candles, geom) {
  if (!canvas || !geom) return;
  const w = canvas.clientWidth || 900;
  const h = canvas.clientHeight || 100;
  const dpr = Math.min(typeof devicePixelRatio === "number" ? devicePixelRatio : 1, 2);
  const prev = volPaneSurface.get(canvas);
  if (!prev || prev.w !== w || prev.h !== h || prev.dpr !== dpr) {
    canvas.width = Math.floor(w * dpr);
    canvas.height = Math.floor(h * dpr);
    volPaneSurface.set(canvas, { w, h, dpr });
  }
  const ctx = canvas.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);
  ctx.fillStyle = "#0d141c";
  ctx.fillRect(0, 0, w, h);
  if (!candles?.length) return;
  const left = geom.left;
  const right = geom.right;
  const start = geom.start;
  const count = geom.count;
  const top = 6;
  const bottom = h - 6;
  const slot = (right - left) / Math.max(count, 1);
  let maxVol = 1;
  const i0 = Math.max(0, Math.floor(start));
  const i1 = Math.min(candles.length - 1, Math.ceil(start + count));
  for (let i = i0; i <= i1; i++) maxVol = Math.max(maxVol, candles[i].volume || 0);
  for (let i = i0; i <= i1; i++) {
    const c = candles[i];
    const x = left + (i - start + 0.5) * slot;
    const bw = Math.max(2, slot * 0.7);
    const vh = ((c.volume || 0) / maxVol) * (bottom - top) * 0.55;
    ctx.fillStyle = "#243044";
    ctx.fillRect(x - bw / 2, bottom - vh, bw, vh);
    const dh = Math.abs(c.delta || 0) / maxVol * (bottom - top) * 0.4;
    ctx.fillStyle = (c.delta || 0) >= 0 ? "rgba(61,214,140,.75)" : "rgba(255,107,122,.75)";
    ctx.fillRect(x - bw / 2, bottom - dh - 2, bw, dh);
  }
}

function fmtNyTapeTs(tsNs) {
  if (typeof fmtNyTime === "function") return `${fmtNyTime(tsNs, true)} ET`;
  return String(tsNs);
}

function snapshotOffsets(snap) {
  if (Array.isArray(snap?.offsets) && snap.offsets.length >= 4) return snap.offsets;
  return [
    (snap?.sweeps || []).length,
    (snap?.absorptions || []).length,
    (snap?.big_trades || []).length,
    (snap?.options_flow || []).length,
  ];
}

function eventsAfterOffset(events, currentOffset, alertOffset) {
  if (!Number.isFinite(alertOffset) || !Number.isFinite(currentOffset)) return [];
  const added = Math.max(0, currentOffset - alertOffset);
  if (!added) return [];
  return events.slice(Math.max(0, events.length - added));
}

function evaluateAlerts(snap, activeSymbol) {
  if (!snap || snap.root !== activeSymbol) return false;
  const base = appState()?.baseSnapshot?.root === activeSymbol ? appState().baseSnapshot : snap;
  let dirty = false;
  const price = snap.last_price;
  const sweeps = base.sweeps || [];
  const big = base.big_trades || [];
  const offsets = snapshotOffsets(base);
  for (const a of chartFeat.alerts) {
    if (a.fired || a.symbol !== activeSymbol) continue;
    if (a.sweepOffset == null) a.sweepOffset = offsets[0];
    if (a.bigOffset == null) a.bigOffset = offsets[2];
    let message = null;
    if (a.type === "price_above" && price != null && a.level != null && price >= a.level) {
      message = `${activeSymbol} crossed above ${a.level}`;
    } else if (a.type === "price_below" && price != null && a.level != null && price <= a.level) {
      message = `${activeSymbol} crossed below ${a.level}`;
    } else if (a.type === "sweep") {
      const sweep = eventsAfterOffset(sweeps, offsets[0], a.sweepOffset).at(-1);
      if (sweep) message = `${activeSymbol} new sweep ${sweep.direction}`;
    } else if (a.type === "big") {
      const trade = eventsAfterOffset(big, offsets[2], a.bigOffset)
        .find((t) => t.size >= (a.minSize || 40));
      if (trade) message = `${activeSymbol} big trade ${trade.size} @ ${trade.price}`;
    }
    if (message) {
      a.fired = true;
      dirty = true;
      pushNotification(message);
    }
  }
  for (const a of chartFeat.otherAlerts || []) {
    if (a.fired || (a.type !== "price_above" && a.type !== "price_below")) continue;
    const other = (snap.symbols || []).find((s) => s.root === a.symbol);
    const p = other?.last_price;
    if (p == null || a.level == null) continue;
    const above = a.type === "price_above" && p >= a.level;
    const below = a.type === "price_below" && p <= a.level;
    if (above || below) {
      a.fired = true;
      dirty = true;
      pushNotification(`${a.symbol} crossed ${above ? "above" : "below"} ${a.level}`);
    }
  }
  if (dirty) {
    const firedIds = new Set(
      chartFeat.alerts.concat(chartFeat.otherAlerts || []).filter((a) => a.fired).map((a) => `${a.symbol}:${a.id}`),
    );
    const stored = loadAllAlertsFromStorage();
    stored.forEach((a) => {
      if (firedIds.has(`${a.symbol}:${a.id}`)) a.fired = true;
    });
    persistAlerts(stored);
    renderAlertsList();
  }
  return dirty;
}

function renderStaticOrderflowFallback(host, snap) {
  host.replaceChildren();
  const note = document.createElement("p");
  note.className = "note";
  note.textContent = "Depth requires the Flowline server. Recent big trades:";
  host.appendChild(note);
  const tape = document.createElement("div");
  tape.className = "of-tape";
  (snap?.big_trades || []).slice(-40).reverse().forEach((t) => {
    const row = document.createElement("div");
    row.className = `of-row ${t.side === "buy" ? "buy" : t.side === "sell" ? "sell" : ""}`;
    row.textContent = `${fmtNyTapeTs(t.ts_event)} ${Number(t.price).toFixed(2)} · ${t.size} ${t.side || ""}`;
    tape.appendChild(row);
  });
  host.appendChild(tape);
}

async function pollOrderflow(symbol, staticMode, snap) {
  if (!chartFeat.orderflowOpen || document.hidden) return;
  const host = document.getElementById("orderflow-body");
  if (!host) return;
  if (chartFeat.orderflowInFlight) return;
  const token = ++chartFeat.orderflowToken;
  chartFeat.orderflowSymbol = symbol;
  if (staticMode) {
    renderStaticOrderflowFallback(host, snap || appState()?.snapshot);
    return;
  }
  chartFeat.orderflowInFlight = true;
  const controller = typeof AbortController === "function" ? new AbortController() : null;
  const timeout = controller ? setTimeout(() => controller.abort(), 5000) : null;
  try {
    const res = await fetch(
      `/api/orderflow?symbol=${encodeURIComponent(symbol)}&depth=10&trades=100`,
      controller ? { signal: controller.signal } : undefined,
    );
    if (!res.ok) throw new Error(String(res.status));
    const data = await res.json();
    if (token !== chartFeat.orderflowToken || symbol !== chartFeat.orderflowSymbol) return;
    const root = data.root || data.symbol;
    if (root && root !== chartFeat.orderflowSymbol) return;
    renderOrderflow(host, data);
  } catch {
    if (token === chartFeat.orderflowToken && symbol === chartFeat.orderflowSymbol) {
      host.replaceChildren();
      host.textContent = "Order flow unavailable. Start Flowline serve for DOM depth.";
    }
  } finally {
    if (timeout != null) clearTimeout(timeout);
    if (token === chartFeat.orderflowToken) chartFeat.orderflowInFlight = false;
  }
}

function updateOrderflowRows(container, rows) {
  for (let i = 0; i < rows.length; i++) {
    let row = container.children[i];
    if (!row) {
      row = document.createElement("div");
      container.appendChild(row);
    }
    const [cls, text] = rows[i];
    if (row.className !== cls) row.className = cls;
    if (row.textContent !== text) row.textContent = text;
  }
  while (container.children.length > rows.length) {
    container.removeChild(container.children[container.children.length - 1]);
  }
}

function renderOrderflow(host, data) {
    const digest = JSON.stringify({
    root: data.root,
    last: data.last_price,
    asks: data.asks,
    bids: data.bids,
    trades: data.trades,
    l1: !!data.l1_only,
  });
  if (chartFeat.orderflowDigest === digest && host.childElementCount > 0) return;
  chartFeat.orderflowDigest = digest;
  let grid = host.querySelector(".of-grid");
  const initial = !grid;
  if (initial) {
    host.replaceChildren();
    grid = document.createElement("div");
    grid.className = "of-grid";
    const ladder = document.createElement("div");
    ladder.className = "of-ladder";
    const tape = document.createElement("div");
    tape.className = "of-tape";
    const heading = (text) => {
      const el = document.createElement("h4");
      el.textContent = text;
      return el;
    };
    const section = (cls) => {
      const el = document.createElement("div");
      el.className = cls;
      return el;
    };
    ladder.append(heading("Asks"), section("of-asks"), section("of-mid"), heading("Bids"), section("of-bids"));
    tape.append(heading("Time & Sales"), section("of-trades"));
    grid.append(ladder, tape);
    host.appendChild(grid);
  }
  updateOrderflowRows(grid.querySelector(".of-asks"), (data.asks || []).slice().reverse()
    .map(([price, size]) => ["of-row ask", `${Number(price).toFixed(2)} · ${size}`]));
  const mid = grid.querySelector(".of-mid");
  const depth = data.l1_only ? " · L1" : "";
  const last = data.last_price != null ? `Last ${Number(data.last_price).toFixed(2)}${depth}` : `Last —${depth}`;
  if (mid.textContent !== last) mid.textContent = last;
  updateOrderflowRows(grid.querySelector(".of-bids"), (data.bids || [])
    .map(([price, size]) => ["of-row bid", `${Number(price).toFixed(2)} · ${size}`]));
  updateOrderflowRows(grid.querySelector(".of-trades"), (data.trades || [])
    .map((t) => [`of-row ${t.side || "none"}`, `${fmtNyTapeTs(Number(t.ts))} ${Number(t.price).toFixed(2)} · ${t.size}`]));
  if (initial) {
    const ladder = grid.querySelector(".of-ladder");
    ladder.scrollTop = Math.max(0, mid.offsetTop - ladder.clientHeight / 2 + mid.clientHeight / 2);
  }
}

function refreshOrderflowOnSymbolChange() {
  if (!chartFeat.orderflowOpen) return;
  chartFeat.orderflowToken += 1;
  chartFeat.orderflowInFlight = false;
  chartFeat.orderflowDigest = null;
  const st = appState();
  const sym = st?.symbol || "NQ";
  chartFeat.orderflowSymbol = sym;
  const host = document.getElementById("orderflow-body");
  if (host) {
    host.replaceChildren();
    const note = document.createElement("p");
    note.className = "note";
    note.textContent = "Loading order flow…";
    host.appendChild(note);
  }
  pollOrderflow(sym, st?.staticMode, st?.snapshot);
}

function toggleOrderflowPanel(open) {
  chartFeat.orderflowOpen = open;
  const panel = document.getElementById("orderflow-panel");
  if (panel) panel.classList.toggle("hidden-panel", !open);
  if (chartFeat.orderflowTimer) clearInterval(chartFeat.orderflowTimer);
  chartFeat.orderflowTimer = null;
  if (open) {
    const st = appState();
    pollOrderflow(st?.symbol || "NQ", st?.staticMode, st?.snapshot);
    let ticks = 0;
    chartFeat.orderflowTimer = setInterval(() => {
      const s = appState();
      ticks += 1;
      // Historical data changes infrequently; refresh it every two seconds.
      if (s?.mode === "historical" && ticks % 4 !== 0) return;
      pollOrderflow(s?.symbol || "NQ", s?.staticMode, s?.snapshot);
    }, 500);
  }
}

function syncWorkspaceTimeframeUi(ws) {
  const st = appState();
  if (st) {
    const secs = typeof parseBarSecs === "function" ? parseBarSecs(ws.barSecs) : ws.barSecs;
    st.barSecs = st.staticMode && typeof nativeBarSecs === "function" && nativeBarSecs(secs) !== 15 ? 15 : (secs || 15);
    const hours = typeof parseLookbackHours === "function" ? parseLookbackHours(ws.range) : null;
    st.range = hours && typeof lookbackLabel === "function" ? lookbackLabel(hours) : st.range;
    ws.barSecs = st.barSecs;
    ws.range = st.range;
  }
  const rangeBtn = document.querySelector(`.range-switch button[data-range="${ws.range}"]`);
  document.querySelectorAll(".range-switch button").forEach((btn) => {
    btn.classList.toggle("active", btn === rangeBtn);
  });
  if (typeof syncTimeframeUi === "function") syncTimeframeUi();
  const tf = document.getElementById("bar-tf");
  const custom = document.getElementById("bar-tf-custom");
  if (tf && typeof BAR_PRESETS !== "undefined") {
    tf.value = BAR_PRESETS.includes(ws.barSecs) ? String(ws.barSecs) : "custom";
    if (custom) {
      custom.classList.toggle("hidden", BAR_PRESETS.includes(ws.barSecs));
      if (!BAR_PRESETS.includes(ws.barSecs)) custom.value = `${ws.barSecs}s`;
    }
  }
}

function applyWorkspaceToUi(ws) {
  const st = appState();
  const sym = ws.symbol || st?.symbol || "NQ";
  const chartType = document.getElementById("chart-type");
  if (chartType) chartType.value = ws.chartType;
  try { localStorage.setItem("flowline.chartType", ws.chartType); } catch {}
  ["ind-sma", "ind-ema", "ind-vwap", "ind-volpane"].forEach((id, i) => {
    const el = document.getElementById(id);
    if (!el) return;
    const on = [ws.indicators.sma20, ws.indicators.ema50, ws.indicators.vwap, ws.indicators.volPane][i];
    el.checked = on;
    try { localStorage.setItem(`flowline.${id}`, on ? "1" : "0"); } catch {}
    if (id === "ind-volpane") {
      const volPane = document.getElementById("vol-pane");
      if (volPane) volPane.classList.toggle("hidden", !on);
    }
  });
  applyLayerState(ws.layers || {});
  if (typeof imprintState !== "undefined" && document.getElementById("imprint-type")) {
    imprintState.type = ws.imprintType;
    document.getElementById("imprint-type").value = ws.imprintType;
  }
  chartFeat.drawings = Array.isArray(ws.drawings) ? ws.drawings : [];
  saveDrawings(sym);
  syncWorkspaceTimeframeUi(ws);
  chartFeat.selectedId = null;
  chartFeat.drag = null;
  let switched = false;
  if (st && sym !== st.symbol) {
    const symEl = document.getElementById("symbol");
    if (symEl) symEl.value = sym;
    if (symEl && typeof symEl.onchange === "function") {
      symEl.onchange({ target: symEl });
      switched = true;
    } else {
      st.symbol = sym;
      loadAlerts(sym);
    }
  }
  loadDrawings(sym);
  invalidateChartCaches();
  if (typeof scheduleDraw === "function") scheduleDraw();
  return switched;
}

function bindFeatureControls() {
  const menus = [...document.querySelectorAll("details.more-menu")];
  menus.forEach((menu) => {
    menu.addEventListener("toggle", () => {
      if (!menu.open) return;
      menus.forEach((other) => {
        if (other !== menu) other.open = false;
      });
    });
  });
  document.getElementById("draw-tool")?.addEventListener("change", (ev) => {
    chartFeat.tool = ev.target.value || "pan";
  });
  document.getElementById("draw-clear")?.addEventListener("click", () => {
    chartFeat.drawings = [];
    saveDrawings(appState()?.symbol);
    if (typeof scheduleDraw === "function") scheduleDraw();
  });
  document.getElementById("draw-undo")?.addEventListener("click", undoDrawingChange);
  document.getElementById("draw-delete")?.addEventListener("click", () => {
    if (!chartFeat.selectedId) return;
    chartFeat.drawings = chartFeat.drawings.filter((d) => d.id !== chartFeat.selectedId);
    chartFeat.selectedId = null;
    saveDrawings(appState()?.symbol);
    if (typeof scheduleDraw === "function") scheduleDraw();
  });
  document.getElementById("toggle-orderflow")?.addEventListener("click", () => toggleOrderflowPanel(!chartFeat.orderflowOpen));
  const chartType = document.getElementById("chart-type");
  if (chartType) {
    try {
      const stored = localStorage.getItem("flowline.chartType");
      if (stored) chartType.value = stored;
    } catch {}
    chartType.addEventListener("change", () => {
      try { localStorage.setItem("flowline.chartType", chartType.value); } catch {}
      chartFeat.indicatorCache = null;
      chartFeat.displayCandleCache = null;
      if (typeof syncTimeframeUi === "function") syncTimeframeUi();
      if (typeof scheduleDraw === "function") scheduleDraw();
    });
  }
  ["ind-sma", "ind-ema", "ind-vwap", "ind-volpane"].forEach((id) => {
    const el = document.getElementById(id);
    if (!el) return;
    try {
      const stored = localStorage.getItem(`flowline.${id}`);
      if (stored === "0") el.checked = false;
      if (stored === "1") el.checked = true;
    } catch {}
    el.addEventListener("change", () => {
      try { localStorage.setItem(`flowline.${id}`, el.checked ? "1" : "0"); } catch {}
      chartFeat.indicatorCache = null;
      const volPane = document.getElementById("vol-pane");
      if (id === "ind-volpane" && volPane) volPane.classList.toggle("hidden", !el.checked);
      if (typeof scheduleDraw === "function") scheduleDraw();
    });
  });
  document.getElementById("ws-save")?.addEventListener("click", () => {
    const name = (document.getElementById("ws-name")?.value || "Default").trim();
    const st = appState();
    const ws = validateWorkspace({
      name,
      symbol: st?.symbol || "NQ",
      chartType: document.getElementById("chart-type")?.value,
      indicators: {
        sma20: document.getElementById("ind-sma")?.checked,
        ema50: document.getElementById("ind-ema")?.checked,
        vwap: document.getElementById("ind-vwap")?.checked,
        volPane: document.getElementById("ind-volpane")?.checked,
      },
      layers: collectLayerState(),
      drawings: chartFeat.drawings,
      barSecs: st?.barSecs,
      range: st?.range,
      imprintType: typeof imprintState !== "undefined" ? imprintState.type : "off",
    });
    if (!ws) return;
    loadWorkspacesMap();
    chartFeat.workspaces[name] = ws;
    saveWorkspacesMap();
    const sel = document.getElementById("ws-select");
    if (sel) sel.value = name;
    pushNotification(`Saved workspace “${name}”`);
  });
  document.getElementById("ws-load")?.addEventListener("click", () => {
    const typed = document.getElementById("ws-name")?.value?.trim();
    const name = typed || document.getElementById("ws-select")?.value;
    loadWorkspacesMap();
    const ws = validateWorkspace(chartFeat.workspaces[name]);
    if (!ws) {
      pushNotification("Workspace not found");
      return;
    }
    const sel = document.getElementById("ws-select");
    if (sel) sel.value = name;
    const switched = applyWorkspaceToUi(ws);
    if (!switched && typeof loadHistory === "function") {
      if (typeof releaseSnapshotMemory === "function") releaseSnapshotMemory();
      loadHistory(ws.range);
    }
    pushNotification(`Loaded workspace “${ws.name}”`);
  });
  document.getElementById("ws-select")?.addEventListener("change", (ev) => {
    const nameEl = document.getElementById("ws-name");
    if (nameEl) nameEl.value = ev.target.value;
  });
  document.getElementById("alert-add")?.addEventListener("click", () => {
    const st = appState();
    const sym = st?.symbol || "NQ";
    const type = document.getElementById("alert-type")?.value || "price_above";
    const levelRaw = document.getElementById("alert-level")?.value;
    const minSize = Number(document.getElementById("alert-minsize")?.value) || 40;
    const since = st?.snapshot?.last_ts || Date.now() * 1e6;
    if ((type === "price_above" || type === "price_below") && (levelRaw == null || String(levelRaw).trim() === "")) return;
    const level = Number(levelRaw);
    if ((type === "price_above" || type === "price_below") && !Number.isFinite(level)) return;
    const stored = loadAllAlertsFromStorage();
    if (stored.length >= ALERT_LIMIT) {
      pushNotification(`Alert limit is ${ALERT_LIMIT}. Remove an alert before adding another.`);
      return;
    }
    const offsets = snapshotOffsets(st?.baseSnapshot || st?.snapshot);
    const alert = validateAlert({
      id: `a${Date.now()}`,
      symbol: sym,
      type,
      level,
      minSize,
      since,
      sweepOffset: offsets[0],
      bigOffset: offsets[2],
      fired: false,
    });
    if (!alert) return;
    chartFeat.alerts.push(alert);
    saveAlertsForSymbol(sym, chartFeat.alerts);
    renderAlertsList();
    pushNotification("Alert added");
  });
  document.getElementById("help-btn")?.addEventListener("click", () => {
    const helpPanel = document.getElementById("help-panel");
    if (!helpPanel) return;
    chartFeat.helpOpen = !chartFeat.helpOpen;
    helpPanel.classList.toggle("hidden", !chartFeat.helpOpen);
  });
}

function handleDrawingPointer(ev, geom, phase) {
  const st = appState();
  if (chartFeat.tool === "pan" && phase === "down" && geom) {
    const { mx, my } = typeof canvasPoint === "function" ? canvasPoint(ev) : { mx: 0, my: 0 };
    const hit = hitTestDrawing(geom, mx, my);
    chartFeat.selectedId = hit;
    if (hit && typeof scheduleDraw === "function") scheduleDraw();
    return false;
  }
  if (chartFeat.tool === "pan" || !geom) return false;
  const { mx, my } = typeof canvasPoint === "function" ? canvasPoint(ev) : { mx: 0, my: 0 };
  const anchor = geomTsPrice(geom, mx, my);
  if (phase === "down") {
    if (ev.button != null && ev.button !== 0) return true;
    if (mx < geom.left || mx > geom.right || my < geom.top || my > geom.bottom) return false;
    try { ev.target?.setPointerCapture?.(ev.pointerId); } catch {}
    chartFeat.drag = {
      type: chartFeat.tool,
      ...anchor,
      t1: anchor.ts,
      p1: anchor.price,
      id: `d${Date.now()}`,
    };
    return true;
  }
  if (phase === "move" && chartFeat.drag) {
    const a = geomTsPrice(geom, mx, my);
    chartFeat.drag.t1 = a.ts;
    chartFeat.drag.p1 = a.price;
    if (typeof scheduleDraw === "function") scheduleDraw();
    return true;
  }
  if (phase === "up" && chartFeat.drag) {
    if (ev.type === "pointercancel") {
      chartFeat.drag = null;
      if (typeof scheduleDraw === "function") scheduleDraw();
      return true;
    }
    const d = validateDrawing({
      id: chartFeat.drag.id,
      type: chartFeat.drag.type,
      t0: chartFeat.drag.ts,
      p0: chartFeat.drag.price,
      t1: chartFeat.drag.t1,
      p1: chartFeat.drag.p1,
    });
    chartFeat.drag = null;
    if (d) {
      chartFeat.drawings.push(d);
      chartFeat.selectedId = d.id;
      saveDrawings(st?.symbol);
    }
    if (typeof scheduleDraw === "function") scheduleDraw();
    return true;
  }
  return false;
}

function bindKeyboardShortcuts() {
  window.addEventListener("keydown", (ev) => {
    if (isTypingTarget(document.activeElement)) return;
    if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === "z") {
      ev.preventDefault();
      undoDrawingChange();
      return;
    }
    if (ev.key === "Escape") {
      chartFeat.tool = "pan";
      chartFeat.drag = null;
      if (typeof scheduleDraw === "function") scheduleDraw();
      const sel = document.getElementById("draw-tool");
      if (sel) sel.value = "pan";
      return;
    }
    if (ev.key === "ArrowUp") {
      ev.preventDefault();
      if (typeof panPriceByPixels === "function") panPriceByPixels(-24);
    } else if (ev.key === "ArrowDown") {
      ev.preventDefault();
      if (typeof panPriceByPixels === "function") panPriceByPixels(24);
    } else if (ev.key === "ArrowLeft") {
      ev.preventDefault();
      if (typeof panBars === "function") panBars(-3);
    } else if (ev.key === "ArrowRight") {
      ev.preventDefault();
      if (typeof panBars === "function") panBars(3);
    } else if (ev.key === "?") {
      const helpPanel = document.getElementById("help-panel");
      if (helpPanel) {
        chartFeat.helpOpen = !chartFeat.helpOpen;
        helpPanel.classList.toggle("hidden", !chartFeat.helpOpen);
      }
    }
  });
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) return;
    if (typeof drawPendingWhileHidden !== "undefined" && drawPendingWhileHidden) {
      drawPendingWhileHidden = false;
    }
    if (typeof refreshPanelsIfVisible === "function") refreshPanelsIfVisible();
    else if (typeof scheduleDraw === "function") scheduleDraw();
  });
}

function initChartFeatures(symbol) {
  loadDrawings(symbol);
  loadAlerts(symbol);
  loadWorkspacesMap();
  bindFeatureControls();
  bindKeyboardShortcuts();
}