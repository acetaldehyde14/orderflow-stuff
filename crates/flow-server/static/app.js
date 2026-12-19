const state = {
  symbol: "ES",
  mode: "historical",
  snapshot: null,
  source: "sample",
  staticMode: false,
  bases: {},
  liveSnap: null,
  liveStep: 0,
};

const $ = (id) => document.getElementById(id);
let staticLiveTimer = null;

function fmt(n, d = 2) {
  if (n === null || n === undefined || Number.isNaN(n)) return "—";
  return Number(n).toLocaleString(undefined, { minimumFractionDigits: d, maximumFractionDigits: d });
}

function fmtTs(ns) {
  if (!ns) return "—";
  return new Date(ns / 1e6).toLocaleTimeString();
}

function chartHeight() {
  return window.innerWidth <= 640 ? 320 : 460;
}

function prepareCanvas(canvas, cssHeight) {
  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  const cssW = Math.max(1, Math.floor(canvas.clientWidth || canvas.parentElement.clientWidth || 320));
  const cssH = Math.max(1, Math.floor(cssHeight));
  canvas.style.height = `${cssH}px`;
  canvas.width = Math.floor(cssW * dpr);
  canvas.height = Math.floor(cssH * dpr);
  const ctx = canvas.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, cssW, cssH);
  return { ctx, w: cssW, h: cssH };
}

async function readJson(url, options) {
  const res = await fetch(url, options);
  if (!res.ok) throw new Error(`${url} ${res.status}`);
  return res.json();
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

async function loadSnapshot() {
  if (!state.staticMode) {
    const body = await readJson(`/api/snapshot?symbol=${state.symbol}&candles=180`);
    state.mode = body.mode;
    state.source = body.source;
    applySnapshot(body.snapshot, body.note);
    return;
  }
  state.source = "sample";
  const body = await loadStaticBody(state.symbol);
  if (state.mode === "live") {
    if (!state.liveSnap) state.liveSnap = structuredClone(body.snapshot);
    applySnapshot(state.liveSnap, staticNote());
    return;
  }
  state.liveSnap = null;
  applySnapshot(structuredClone(body.snapshot), staticNote());
}

function staticNote() {
  if (state.mode === "live") {
    return "Published sample view: simulated live ticks on the built-in ES/NQ tape. The Rust analytics server is not running on this host.";
  }
  return "Published sample view of the built-in ES/NQ tape. Run the Rust server locally for Databento history, DBN files, and live streaming.";
}

function applySnapshot(snap, note) {
  if (!snap) return;
  state.snapshot = snap;
  $("last-price").textContent = fmt(snap.last_price);
  $("cvd").textContent = snap.cvd;
  $("cvd").style.color = snap.cvd >= 0 ? "var(--green)" : "var(--red)";
  $("poc").textContent = fmt(snap.volume_profile?.poc);
  $("source").textContent = state.mode === "live" && (state.source === "sample" || state.staticMode) ? "simulated" : state.source;
  $("banner").textContent = note || bannerText();
  $("mode-hist").classList.toggle("active", state.mode === "historical");
  $("mode-live").classList.toggle("active", state.mode === "live");
  $("candle-meta").textContent = `${snap.candles.length} bars · delta ${snap.candles.at(-1)?.delta ?? 0}`;
  $("vp-meta").textContent = `7-day range · VA ${fmt(snap.volume_profile.val)} – ${fmt(snap.volume_profile.vah)}`;
  drawChart(snap);
  drawProfile(snap);
  drawTpo(snap);
  renderFeeds(snap);
  renderOptions(snap);
  renderGex(snap);
  renderFootprint(snap);
}

function bannerText() {
  if (state.staticMode) return staticNote();
  if (state.mode === "live" && state.source === "sample") {
    return "Live simulated tick stream on the built-in sample. No DATABENTO_API_KEY is set.";
  }
  return `${state.mode} · ${state.source}`;
}

function priceRange(snap) {
  const candles = snap.candles || [];
  let lo = Infinity, hi = -Infinity;
  for (const c of candles) {
    lo = Math.min(lo, c.low);
    hi = Math.max(hi, c.high);
  }
  if (!Number.isFinite(lo)) return { lo: 0, hi: 1 };
  const pad = (hi - lo) * 0.06 || 1;
  return { lo: lo - pad, hi: hi + pad };
}

function drawChart(snap) {
  const canvas = $("chart");
  const { ctx, w, h } = prepareCanvas(canvas, chartHeight());
  const candles = snap.candles || [];
  if (!candles.length) return;
  const { lo, hi } = priceRange(snap);
  const left = 8, right = w - 78, top = 12, bottom = h - 24;
  const y = (px) => top + (hi - px) / (hi - lo) * (bottom - top);
  const slot = (right - left) / candles.length;
  const showMk = $("show-markers").checked;

  ctx.strokeStyle = "#223044";
  ctx.fillStyle = "#8ea0b5";
  ctx.font = "11px sans-serif";
  for (let i = 0; i <= 4; i++) {
    const px = lo + (hi - lo) * i / 4;
    const yy = y(px);
    ctx.beginPath(); ctx.moveTo(left, yy); ctx.lineTo(right, yy); ctx.stroke();
    ctx.fillText(fmt(px), right + 6, yy + 3);
  }

  candles.forEach((c, i) => {
    const x = left + i * slot + slot / 2;
    const up = c.close >= c.open;
    ctx.strokeStyle = up ? "#3dd68c" : "#ff6b7a";
    ctx.fillStyle = up ? "#1f8f5a" : "#a33b48";
    ctx.beginPath();
    ctx.moveTo(x, y(c.high));
    ctx.lineTo(x, y(c.low));
    ctx.stroke();
    const topBody = y(Math.max(c.open, c.close));
    const botBody = y(Math.min(c.open, c.close));
    const bw = Math.max(2, slot * 0.55);
    ctx.fillRect(x - bw / 2, topBody, bw, Math.max(1, botBody - topBody));
  });

  if (showMk) {
    const start = candles[0].start_ns;
    const end = candles.at(-1).start_ns + 15e9;
    const mark = (ts, price, color, label) => {
      if (ts < start || ts > end) return;
      const idx = candles.findIndex((c, i) => ts >= c.start_ns && (i === candles.length - 1 || ts < candles[i + 1].start_ns));
      if (idx < 0) return;
      const x = left + idx * slot + slot / 2;
      const yy = y(price);
      ctx.fillStyle = color;
      ctx.beginPath();
      ctx.arc(x, yy, 4, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillText(label, x + 5, yy - 4);
    };
    (snap.sweeps || []).slice(-30).forEach((s) => mark(s.ts_event, s.end_price, "#5aa7ff", "S"));
    (snap.absorptions || []).slice(-30).forEach((s) => mark(s.ts_event, s.price, "#f0b429", "A"));
    (snap.big_trades || []).slice(-30).forEach((s) => mark(s.ts_event, s.price, "#d2a8ff", "B"));
  }
}

function drawProfile(snap) {
  const canvas = $("vp");
  const { ctx, w, h } = prepareCanvas(canvas, chartHeight());
  const levels = snap.volume_profile?.levels || [];
  if (!levels.length || !(snap.candles || []).length) return;
  const prices = levels.map((l) => l.price);
  const lo = Math.min(...prices);
  const hi = Math.max(...prices);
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
  const maxVol = Math.max(...bucket.map((b) => b.buy + b.sell), 1);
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
    const { ctx } = prepareCanvas(canvas, 280);
    ctx.fillStyle = "#8ea0b5";
    ctx.font = "13px sans-serif";
    ctx.fillText("No RTH TPO session in the current window.", 16, 28);
    return;
  }
  $("tpo-meta").textContent = `${tpo.session_date} · IB ${fmt(tpo.ib_low)}–${fmt(tpo.ib_high)} · POC ${fmt(tpo.poc)} · VA ${fmt(tpo.val)}–${fmt(tpo.vah)}`;
  const levels = [...tpo.levels].sort((a, b) => b.price - a.price);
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
    if (lvl.price >= tpo.ib_low && lvl.price <= tpo.ib_high) {
      ctx.fillStyle = "#1b3348";
      ctx.fillRect(0, y - 2, 78, row);
    }
    ctx.fillStyle = isPoc ? "#f5d76e" : "#c5d4e6";
    ctx.font = "12px sans-serif";
    ctx.fillText(fmt(lvl.price), 8, y + 12);
    ctx.fillStyle = lvl.price >= tpo.ib_low && lvl.price <= tpo.ib_high ? "#9ad0ff" : "#d5deea";
    ctx.fillText(lvl.letters, 92, y + 12);
    ctx.fillStyle = "#8ea0b5";
    ctx.fillText(String(lvl.count), 92 + lvl.letters.length * 8 + 12, y + 12);
  });
  const pane = $("tpo-pane");
  requestAnimationFrame(() => {
    pane.scrollTop = Math.max(0, pocY - 90);
  });
}

function renderFootprint(snap) {
  const candle = (snap.candles || []).at(-1);
  const host = $("footprint");
  host.parentElement.querySelector(".footprint-head").style.display = $("show-footprint").checked ? "" : "none";
  host.style.display = $("show-footprint").checked ? "" : "none";
  if (!candle) {
    host.innerHTML = "";
    return;
  }
  const fp = candle.footprint || { levels: [] };
  $("fp-meta").textContent = `delta ${candle.delta} · buy ${candle.buy_volume} · sell ${candle.sell_volume}` +
    (fp.unfinished_high ? " · unfinished high" : "") +
    (fp.unfinished_low ? " · unfinished low" : "");
  const levels = [...(fp.levels || [])].sort((a, b) => b.price - a.price);
  host.innerHTML = levels.map((lvl) => {
    const cls = lvl.buy_imbalance ? "buy" : lvl.sell_imbalance ? "sell" : "";
    const tag = lvl.buy_imbalance ? "buy imb" : lvl.sell_imbalance ? "sell imb" : (lvl.high_volume_node ? "HVN" : "");
    return `<div class="fp-cell ${cls}"><b>${fmt(lvl.price)}</b><span>${lvl.bid_volume} × ${lvl.ask_volume} · Δ ${lvl.delta}${tag ? " · " + tag : ""}</span></div>`;
  }).join("") || `<div class="fp-cell"><span>No trades in the latest candle</span></div>`;
}

function sideClass(side) {
  return side === "buy" ? "buy" : side === "sell" ? "sell" : "";
}

function renderFeeds(snap) {
  $("sweeps").innerHTML = (snap.sweeps || []).slice().reverse().slice(0, 40).map((s) =>
    `<div class="row"><span>${fmtTs(s.ts_event)}</span><span class="${sideClass(s.direction)}">${s.direction} ${fmt(s.start_price)} → ${fmt(s.end_price)} · ${s.levels_swept} lvls</span><span>${s.total_size}</span></div>`
  ).join("") || `<div class="row"><span></span><span>No sweeps yet</span><span></span></div>`;

  $("absorptions").innerHTML = (snap.absorptions || []).slice().reverse().slice(0, 40).map((s) =>
    `<div class="row"><span>${fmtTs(s.ts_event)}</span><span class="${sideClass(s.aggressor)}">${s.mode} @ ${fmt(s.price)} · ${s.aggressive_volume}${s.iceberg ? " · iceberg" : ""}${s.reloaded ? " · reload" : ""}</span><span>${s.aggressor}</span></div>`
  ).join("") || `<div class="row"><span></span><span>No absorption yet</span><span></span></div>`;

  $("big-trades").innerHTML = (snap.big_trades || []).slice().reverse().slice(0, 40).map((s) =>
    `<div class="row"><span>${fmtTs(s.ts_event)}</span><span class="${sideClass(s.side)}">${s.side} ${fmt(s.price)}${s.aggregated ? " · agg" : ""}</span><span>${s.size}</span></div>`
  ).join("") || `<div class="row"><span></span><span>No big trades yet</span><span></span></div>`;
}

function renderOptions(snap) {
  $("options-tape").innerHTML = (snap.options_flow || []).slice().reverse().slice(0, 80).map((p) =>
    `<div class="row"><span>${fmtTs(p.ts_event)}</span><span class="${sideClass(p.aggressor)}">${p.symbol} ${p.kind} ${fmt(p.strike, 0)} @ ${fmt(p.price)} · ${p.classification}${p.sweep ? " · sweep" : ""}${p.block ? " · block" : ""}</span><span>prem ${fmt(p.premium, 0)}</span></div>`
  ).join("") || `<div class="row"><span></span><span>No options prints</span><span></span></div>`;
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
  const maxAbs = Math.max(...strikes.map((s) => Math.abs(s.net_gex)), 1);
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
  const bucket = candle.start_ns + (stepIndex > 0 && stepIndex % 38 === 0 ? 15e9 : 0);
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
      trade_count: 1,
      footprint: { levels: [{ price, bid_volume: buy ? 0 : 1, ask_volume: buy ? 1 : 0, delta: buy ? 1 : -1, buy_imbalance: false, sell_imbalance: false, high_volume_node: false }], unfinished_high: false, unfinished_low: false },
    });
    if (snap.candles.length > 180) snap.candles.shift();
  } else {
    candle.close = price;
    candle.high = Math.max(candle.high, price);
    candle.low = Math.min(candle.low, price);
    candle.volume += 1;
    candle.trade_count += 1;
    if (buy) candle.buy_volume += 1;
    else candle.sell_volume += 1;
    candle.delta = candle.buy_volume - candle.sell_volume;
    const levels = candle.footprint?.levels || [];
    let level = levels.find((lvl) => Math.abs(lvl.price - price) < 1e-9);
    if (!level) {
      level = { price, bid_volume: 0, ask_volume: 0, delta: 0, buy_imbalance: false, sell_imbalance: false, high_volume_node: false };
      levels.push(level);
      candle.footprint = candle.footprint || { levels, unfinished_high: false, unfinished_low: false };
      candle.footprint.levels = levels;
    }
    if (buy) level.ask_volume += 1;
    else level.bid_volume += 1;
    level.delta = level.ask_volume - level.bid_volume;
  }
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
    loadStaticBody(state.symbol).then((body) => {
      if (!state.liveSnap) state.liveSnap = structuredClone(body.snapshot);
      state.liveStep += 1;
      applySnapshot(advanceSample(state.liveSnap, state.liveStep), staticNote());
    }).catch((err) => { $("banner").textContent = String(err); });
  }, 400);
}

async function setMode(mode) {
  if (!state.staticMode) {
    try {
      const body = await readJson("/api/mode", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ mode, symbol: state.symbol }),
      });
      state.mode = body.mode;
      state.source = body.source;
      applySnapshot(body.snapshot, body.note);
      return;
    } catch {
      state.staticMode = true;
    }
  }
  state.mode = mode;
  state.source = "sample";
  state.liveSnap = null;
  state.liveStep = 0;
  if (mode === "live") startStaticLive();
  else stopStaticLive();
  await loadSnapshot();
}

function connectWs() {
  if (state.staticMode) return;
  const proto = location.protocol === "https:" ? "wss" : "ws";
  const ws = new WebSocket(`${proto}://${location.host}/api/ws`);
  ws.onopen = () => ws.send(JSON.stringify({ symbol: state.symbol }));
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.data && state.mode === "live") {
      state.source = msg.source || state.source;
      applySnapshot(msg.data, msg.note);
    }
  };
  ws.onclose = () => {
    if (!state.staticMode) setTimeout(connectWs, 1500);
  };
  ws.onerror = () => ws.close();
}

$("symbol").onchange = async (e) => {
  state.symbol = e.target.value;
  state.liveSnap = null;
  state.liveStep = 0;
  await loadSnapshot();
  if (state.staticMode && state.mode === "live") startStaticLive();
};
$("mode-hist").onclick = () => setMode("historical");
$("mode-live").onclick = () => setMode("live");
$("show-footprint").onchange = () => state.snapshot && applySnapshot(state.snapshot, $("banner").textContent);
$("show-markers").onchange = () => state.snapshot && drawChart(state.snapshot);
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
    if (state.snapshot) applySnapshot(state.snapshot, $("banner").textContent);
  }, 120);
});

detectBackend()
  .then(() => loadSnapshot())
  .then(() => connectWs())
  .catch((err) => { $("banner").textContent = String(err); });
setInterval(() => {
  if (state.mode === "historical" && !state.staticMode) loadSnapshot().catch(() => {});
}, 8000);
