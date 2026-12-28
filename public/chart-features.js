/* UI features: drawings, alerts, orderflow panel, workspaces, notifications */
"use strict";

const chartFeat = {
  tool: "pan",
  drawings: [],
  selectedId: null,
  drag: null,
  alerts: [],
  alertHistory: false,
  workspaces: {},
  orderflowOpen: false,
  orderflowTimer: null,
  orderflowInFlight: false,
  indicatorCache: null,
  helpOpen: false,
};

function drawingsStorageKey(symbol) {
  return `flowline.drawings.${symbol || "NQ"}`;
}

function loadDrawings(symbol) {
  try {
    const raw = JSON.parse(localStorage.getItem(drawingsStorageKey(symbol)) || "[]");
    chartFeat.drawings = Array.isArray(raw) ? raw.map(validateDrawing).filter(Boolean) : [];
  } catch {
    chartFeat.drawings = [];
  }
}

function saveDrawings(symbol) {
  try {
    localStorage.setItem(drawingsStorageKey(symbol), JSON.stringify(chartFeat.drawings.slice(-120)));
  } catch {}
}

function alertsStorageKey() {
  return "flowline.alerts";
}

function loadAlerts() {
  try {
    const raw = JSON.parse(localStorage.getItem(alertsStorageKey()) || "[]");
    chartFeat.alerts = Array.isArray(raw) ? raw.slice(0, 40) : [];
  } catch {
    chartFeat.alerts = [];
  }
}

function saveAlerts() {
  try {
    localStorage.setItem(alertsStorageKey(), JSON.stringify(chartFeat.alerts));
  } catch {}
}

function workspacesStorageKey() {
  return "flowline.workspaces";
}

function loadWorkspacesMap() {
  try {
    chartFeat.workspaces = JSON.parse(localStorage.getItem(workspacesStorageKey()) || "{}");
  } catch {
    chartFeat.workspaces = {};
  }
}

function saveWorkspacesMap() {
  try {
    localStorage.setItem(workspacesStorageKey(), JSON.stringify(chartFeat.workspaces));
  } catch {}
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
  const { left, right, top, bottom, start, slot, lo, hi, candles } = geom;
  const idx = Math.max(0, Math.min(candles.length - 1, Math.round(start + (mx - left) / slot - 0.5)));
  const candle = candles[idx];
  const price = hi - (my - top) / (bottom - top) * (hi - lo);
  const frac = (mx - left) / slot - (idx - start);
  const bucketNs = (candles[1]?.start_ns - candles[0]?.start_ns) || 15e9;
  const ts = candle.start_ns + Math.round(frac * bucketNs);
  return { ts, price, idx };
}

function drawUserDrawings(ctx, geom) {
  const { left, right, top, bottom, xAt, y, candles, start } = geom;
  const tsToX = (ts) => {
    let idx = candles.findIndex((c) => c.start_ns >= ts);
    if (idx < 0) idx = candles.length - 1;
    const c = candles[idx];
    const bucket = (candles[1]?.start_ns - candles[0]?.start_ns) || 15e9;
    const frac = (ts - c.start_ns) / bucket;
    return left + (idx - start + frac + 0.5) * geom.slot;
  };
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
    ctx.lineWidth = sel ? 2 : 1.2;
    ctx.setLineDash(d.type === "hline" ? [6, 4] : []);
    if (d.type === "hline") {
      const yy = y(d.p0);
      ctx.beginPath();
      ctx.moveTo(left, yy);
      ctx.lineTo(right, yy);
      ctx.stroke();
    } else if (d.type === "trend" || d.type === "measure") {
      const x0 = tsToX(d.t0);
      const x1 = tsToX(d.t1);
      const y0 = y(d.p0);
      const y1 = y(d.p1);
      ctx.beginPath();
      ctx.moveTo(x0, y0);
      ctx.lineTo(x1, y1);
      ctx.stroke();
      if (d.type === "measure") {
        const midX = (x0 + x1) / 2;
        const midY = (y0 + y1) / 2;
        const bars = Math.abs(d.t1 - d.t0) / ((candles[1]?.start_ns - candles[0]?.start_ns) || 15e9);
        const ticks = Math.abs(d.p1 - d.p0) / (geom.tickSize || 0.25);
        ctx.fillStyle = "#c5d4e6";
        ctx.font = "10px sans-serif";
        ctx.fillText(`${bars.toFixed(1)} bars · ${ticks.toFixed(0)} ticks`, midX + 4, midY - 4);
      }
    } else if (d.type === "rect") {
      const x0 = tsToX(Math.min(d.t0, d.t1));
      const x1 = tsToX(Math.max(d.t0, d.t1));
      const y0 = y(Math.max(d.p0, d.p1));
      const y1 = y(Math.min(d.p0, d.p1));
      ctx.fillStyle = d.color + "22";
      ctx.fillRect(x0, y0, x1 - x0, y1 - y0);
      ctx.strokeRect(x0, y0, x1 - x0, y1 - y0);
    } else if (d.type === "fib") {
      const hi = Math.max(d.p0, d.p1);
      const lo = Math.min(d.p0, d.p1);
      const levels = [0, 0.236, 0.382, 0.5, 0.618, 0.786, 1];
      const x0 = tsToX(d.t0);
      const x1 = tsToX(d.t1);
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
  const { start, count, xAt, y, left, right } = geom;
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

function drawVolumePane(canvas, candles, start, count) {
  if (!canvas) return;
  const ctx = canvas.getContext("2d");
  const w = canvas.clientWidth || 900;
  const h = canvas.clientHeight || 100;
  canvas.width = w * devicePixelRatio;
  canvas.height = h * devicePixelRatio;
  ctx.setTransform(devicePixelRatio, 0, 0, devicePixelRatio, 0, 0);
  ctx.clearRect(0, 0, w, h);
  ctx.fillStyle = "#0d141c";
  ctx.fillRect(0, 0, w, h);
  if (!candles?.length) return;
  const left = 8;
  const right = w - 8;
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

function evaluateAlerts(snap, liveOnly) {
  if (!liveOnly || !snap) return;
  const price = snap.last_price;
  if (price == null) return;
  chartFeat.alerts.forEach((a) => {
    if (a.fired) return;
    if (a.type === "price_above" && price >= a.level) {
      a.fired = true;
      pushNotification(`${snap.root} crossed above ${a.level}`);
    } else if (a.type === "price_below" && price <= a.level) {
      a.fired = true;
      pushNotification(`${snap.root} crossed below ${a.level}`);
    }
  });
  const sweeps = snap.sweeps || [];
  const lastSweep = sweeps[sweeps.length - 1];
  chartFeat.alerts.forEach((a) => {
    if (a.fired || a.type !== "sweep") return;
    if (lastSweep && lastSweep.ts_event > a.since) {
      a.fired = true;
      pushNotification(`${snap.root} new sweep ${lastSweep.direction}`);
    }
  });
  const big = snap.big_trades || [];
  const lastBig = big[big.length - 1];
  chartFeat.alerts.forEach((a) => {
    if (a.fired || a.type !== "big") return;
    if (lastBig && lastBig.ts_event > a.since && lastBig.size >= (a.minSize || 40)) {
      a.fired = true;
      pushNotification(`${snap.root} big trade ${lastBig.size} @ ${lastBig.price}`);
    }
  });
  saveAlerts();
}

async function pollOrderflow(symbol, staticMode) {
  if (!chartFeat.orderflowOpen || document.hidden || chartFeat.orderflowInFlight) return;
  const host = document.getElementById("orderflow-body");
  if (!host) return;
  if (staticMode) {
    host.textContent = "Depth requires the Flowline server. Showing recent big trades as a fallback.";
    return;
  }
  chartFeat.orderflowInFlight = true;
  try {
    const res = await fetch(`/api/orderflow?symbol=${encodeURIComponent(symbol)}&depth=10&trades=100`);
    if (!res.ok) throw new Error(String(res.status));
    const data = await res.json();
    renderOrderflow(host, data);
  } catch {
    host.textContent = "Order flow unavailable. Start Flowline serve for DOM depth.";
  } finally {
    chartFeat.orderflowInFlight = false;
  }
}

function renderOrderflow(host, data) {
  host.replaceChildren();
  const grid = document.createElement("div");
  grid.className = "of-grid";
  const ladder = document.createElement("div");
  ladder.className = "of-ladder";
  const askTitle = document.createElement("h4");
  askTitle.textContent = "Asks";
  ladder.appendChild(askTitle);
  (data.asks || []).slice().reverse().forEach(([price, size]) => {
    const row = document.createElement("div");
    row.className = "of-row ask";
    row.textContent = `${Number(price).toFixed(2)} · ${size}`;
    ladder.appendChild(row);
  });
  const mid = document.createElement("div");
  mid.className = "of-mid";
  mid.textContent = data.last_price != null ? `Last ${Number(data.last_price).toFixed(2)}` : "Last —";
  ladder.appendChild(mid);
  const bidTitle = document.createElement("h4");
  bidTitle.textContent = "Bids";
  ladder.appendChild(bidTitle);
  (data.bids || []).forEach(([price, size]) => {
    const row = document.createElement("div");
    row.className = "of-row bid";
    row.textContent = `${Number(price).toFixed(2)} · ${size}`;
    ladder.appendChild(row);
  });
  const tape = document.createElement("div");
  tape.className = "of-tape";
  const tapeTitle = document.createElement("h4");
  tapeTitle.textContent = "Time & Sales";
  tape.appendChild(tapeTitle);
  (data.trades || []).forEach((t) => {
    const row = document.createElement("div");
    row.className = `of-row ${t.side || "none"}`;
    const ts = new Date(Number(t.ts) / 1e6).toISOString().slice(11, 23);
    row.textContent = `${ts} ${Number(t.price).toFixed(2)} · ${t.size}`;
    tape.appendChild(row);
  });
  grid.append(ladder, tape);
  host.appendChild(grid);
}

function toggleOrderflowPanel(open) {
  chartFeat.orderflowOpen = open;
  const panel = document.getElementById("orderflow-panel");
  if (panel) panel.classList.toggle("hidden-panel", !open);
  if (chartFeat.orderflowTimer) clearInterval(chartFeat.orderflowTimer);
  chartFeat.orderflowTimer = null;
  if (open) {
    pollOrderflow(window.state?.symbol || "NQ", window.state?.staticMode);
    chartFeat.orderflowTimer = setInterval(() => {
      pollOrderflow(window.state?.symbol || "NQ", window.state?.staticMode);
    }, 500);
  }
}

function bindFeatureControls() {
  const toolSelect = document.getElementById("draw-tool");
  if (toolSelect) {
    toolSelect.onchange = () => {
      chartFeat.tool = toolSelect.value || "pan";
    };
  }
  const clearBtn = document.getElementById("draw-clear");
  if (clearBtn) {
    clearBtn.onclick = () => {
      chartFeat.drawings = [];
      saveDrawings(window.state?.symbol);
      if (typeof scheduleDraw === "function") scheduleDraw();
    };
  }
  const delBtn = document.getElementById("draw-delete");
  if (delBtn) {
    delBtn.onclick = () => {
      if (!chartFeat.selectedId) return;
      chartFeat.drawings = chartFeat.drawings.filter((d) => d.id !== chartFeat.selectedId);
      chartFeat.selectedId = null;
      saveDrawings(window.state?.symbol);
      if (typeof scheduleDraw === "function") scheduleDraw();
    };
  }
  const ofBtn = document.getElementById("toggle-orderflow");
  if (ofBtn) {
    ofBtn.onclick = () => toggleOrderflowPanel(!chartFeat.orderflowOpen);
  }
  const chartType = document.getElementById("chart-type");
  if (chartType) {
    try {
      const stored = localStorage.getItem("flowline.chartType");
      if (stored) chartType.value = stored;
    } catch {}
    chartType.onchange = () => {
      try { localStorage.setItem("flowline.chartType", chartType.value); } catch {}
      chartFeat.indicatorCache = null;
      if (typeof scheduleDraw === "function") scheduleDraw();
    };
  }
  ["ind-sma", "ind-ema", "ind-vwap", "ind-volpane"].forEach((id) => {
    const el = document.getElementById(id);
    if (!el) return;
    try {
      const stored = localStorage.getItem(`flowline.${id}`);
      if (stored === "0") el.checked = false;
      if (stored === "1") el.checked = true;
    } catch {}
    el.onchange = () => {
      try { localStorage.setItem(`flowline.${id}`, el.checked ? "1" : "0"); } catch {}
      chartFeat.indicatorCache = null;
      const volPane = document.getElementById("vol-pane");
      if (id === "ind-volpane" && volPane) volPane.classList.toggle("hidden", !el.checked);
      if (typeof redraw === "function") redraw();
    };
  });
  const wsSave = document.getElementById("ws-save");
  if (wsSave) {
    wsSave.onclick = () => {
      const nameEl = document.getElementById("ws-name");
      const name = (nameEl?.value || "Default").trim();
      const layers = {};
      document.querySelectorAll(".layer-toggles input[type=checkbox]").forEach((el) => {
        layers[el.id] = el.checked;
      });
      const ws = validateWorkspace({
        name,
        chartType: document.getElementById("chart-type")?.value,
        indicators: {
          sma20: document.getElementById("ind-sma")?.checked,
          ema50: document.getElementById("ind-ema")?.checked,
          vwap: document.getElementById("ind-vwap")?.checked,
          volPane: document.getElementById("ind-volpane")?.checked,
        },
        layers,
        barSecs: window.state?.barSecs,
        range: window.state?.range,
        imprintType: typeof imprintState !== "undefined" ? imprintState.type : "off",
      });
      if (!ws) return;
      loadWorkspacesMap();
      chartFeat.workspaces[name] = ws;
      saveWorkspacesMap();
      pushNotification(`Saved workspace “${name}”`);
    };
  }
  const wsLoad = document.getElementById("ws-load");
  if (wsLoad) {
    wsLoad.onclick = () => {
      const name = document.getElementById("ws-name")?.value?.trim();
      loadWorkspacesMap();
      const ws = validateWorkspace(chartFeat.workspaces[name]);
      if (!ws) {
        pushNotification("Workspace not found");
        return;
      }
      if (document.getElementById("chart-type")) document.getElementById("chart-type").value = ws.chartType;
      document.getElementById("ind-sma").checked = ws.indicators.sma20;
      document.getElementById("ind-ema").checked = ws.indicators.ema50;
      document.getElementById("ind-vwap").checked = ws.indicators.vwap;
      document.getElementById("ind-volpane").checked = ws.indicators.volPane;
      for (const [id, on] of Object.entries(ws.layers)) {
        const el = document.getElementById(id);
        if (el) el.checked = on;
      }
      if (typeof imprintState !== "undefined" && $("imprint-type")) {
        imprintState.type = ws.imprintType;
        $("imprint-type").value = ws.imprintType;
      }
      window.state.range = ws.range;
      window.state.barSecs = ws.barSecs;
      if (typeof loadHistory === "function") loadHistory(ws.range);
      pushNotification(`Loaded workspace “${ws.name}”`);
    };
  }
  const alertAdd = document.getElementById("alert-add");
  if (alertAdd) {
    alertAdd.onclick = () => {
      const type = document.getElementById("alert-type")?.value || "price_above";
      const level = Number(document.getElementById("alert-level")?.value);
      const minSize = Number(document.getElementById("alert-minsize")?.value) || 40;
      const since = window.state?.snapshot?.last_ts || Date.now() * 1e6;
      if ((type === "price_above" || type === "price_below") && !Number.isFinite(level)) return;
      chartFeat.alerts.push({ type, level, minSize, since, fired: false });
      saveAlerts();
      pushNotification("Alert added");
    };
  }
  const helpBtn = document.getElementById("help-btn");
  const helpPanel = document.getElementById("help-panel");
  if (helpBtn && helpPanel) {
    helpBtn.onclick = () => {
      chartFeat.helpOpen = !chartFeat.helpOpen;
      helpPanel.classList.toggle("hidden", !chartFeat.helpOpen);
    };
  }
}

function handleDrawingPointer(ev, geom, phase) {
  if (chartFeat.tool === "pan" || !geom) return false;
  const { mx, my } = typeof canvasPoint === "function" ? canvasPoint(ev) : { mx: 0, my: 0 };
  const anchor = geomTsPrice(geom, mx, my);
  if (phase === "down") {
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
      saveDrawings(window.state?.symbol);
    }
    if (typeof scheduleDraw === "function") scheduleDraw();
    return true;
  }
  return false;
}

function bindKeyboardShortcuts() {
  window.addEventListener("keydown", (ev) => {
    if (isTypingTarget(document.activeElement)) return;
    if (ev.key === "Escape") {
      chartFeat.tool = "pan";
      chartFeat.drag = null;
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
}

function initChartFeatures(symbol) {
  loadDrawings(symbol);
  loadAlerts();
  loadWorkspacesMap();
  bindFeatureControls();
  bindKeyboardShortcuts();
}