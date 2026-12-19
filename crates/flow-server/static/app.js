const state = {
  symbol: "ES",
  mode: "historical",
  snapshot: null,
  source: "sample",
  staticMode: false,
  bases: {},
  liveSnap: null,
  liveStep: 0,
  hits: [],
  hoverStrike: null,
  chartGeom: null,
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

function fmtExpiry(ns) {
  if (!ns) return "—";
  return new Date(ns / 1e6).toLocaleDateString(undefined, { month: "short", day: "numeric" });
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
    const body = await readJson(`/api/snapshot?symbol=${state.symbol}&candles=800`);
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
  $("vp-panel").classList.toggle("hidden-panel", !layerOn("show-vp"));
  $("tpo-panel").classList.toggle("hidden-panel", !layerOn("show-tpo"));
  drawChart(snap);
  if (layerOn("show-vp")) drawProfile(snap);
  if (layerOn("show-tpo")) drawTpo(snap);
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

function gexLevelBelongs(lvl, last) {
  if (!last || !lvl?.price) return false;
  return Math.abs(lvl.price - last) / Math.abs(last) <= 0.08;
}

function visibleGexLevels(snap, lo, hi) {
  const last = snap.last_price;
  const levels = snap.gex?.levels || [];
  return levels.filter((lvl) => gexLevelBelongs(lvl, last) && lvl.price >= lo && lvl.price <= hi);
}

function keyGexLevels(snap) {
  const last = snap.last_price;
  return (snap.gex?.levels || []).filter((lvl) => gexLevelBelongs(lvl, last) && (lvl.kind === "call_wall" || lvl.kind === "put_wall" || lvl.kind === "gamma_flip"));
}

function priceRange(snap) {
  const candles = snap.candles || [];
  let lo = Infinity, hi = -Infinity;
  for (const c of candles) {
    lo = Math.min(lo, c.low);
    hi = Math.max(hi, c.high);
  }
  if (!Number.isFinite(lo)) return { lo: 0, hi: 1 };
  if (layerOn("show-gex")) {
    const last = snap.last_price || ((lo + hi) / 2);
    const reach = Math.max((hi - lo) * 1.8, Math.abs(last) * 0.008, 8);
    for (const lvl of keyGexLevels(snap)) {
      if (!gexLevelBelongs(lvl, last)) continue;
      if (Math.abs(lvl.price - last) <= reach) {
        lo = Math.min(lo, lvl.price);
        hi = Math.max(hi, lvl.price);
      }
    }
  }
  const pad = (hi - lo) * 0.08 || 1;
  return { lo: lo - pad, hi: hi + pad };
}

function candleIndex(candles, ts) {
  if (!candles.length) return -1;
  if (ts < candles[0].start_ns) return -1;
  const lastEnd = candles.at(-1).start_ns + 15e9;
  if (ts > lastEnd) return candles.length - 1;
  return candles.findIndex((c, i) => ts >= c.start_ns && (i === candles.length - 1 || ts < candles[i + 1].start_ns));
}

function bubbleRadius(size, minSize, maxSize) {
  const t = Math.max(0, Math.min(1, (size - minSize) / Math.max(1, maxSize - minSize)));
  return 5 + t * 9;
}

function drawChart(snap) {
  const canvas = $("chart");
  const { ctx, w, h } = prepareCanvas(canvas, chartHeight());
  const candles = snap.candles || [];
  state.hits = [];
  if (!candles.length) return;
  const { lo, hi } = priceRange(snap);
  const left = 8, right = w - 86, top = 16, bottom = h - 24;
  const y = (px) => top + (hi - px) / (hi - lo) * (bottom - top);
  const slot = (right - left) / candles.length;
  const xAt = (idx) => left + idx * slot + slot / 2;
  state.chartGeom = { left, right, top, bottom, lo, hi, slot, candles };

  ctx.strokeStyle = "#223044";
  ctx.fillStyle = "#8ea0b5";
  ctx.font = "11px sans-serif";
  for (let i = 0; i <= 4; i++) {
    const px = lo + (hi - lo) * i / 4;
    const yy = y(px);
    ctx.beginPath(); ctx.moveTo(left, yy); ctx.lineTo(right, yy); ctx.stroke();
    ctx.fillText(fmt(px), right + 6, yy + 3);
  }

  if (layerOn("show-gex")) drawGexLines(ctx, snap, { left, right, y, lo, hi, bottom });
  if (layerOn("show-vp")) drawProfileRefs(ctx, snap, { left, right, y, lo, hi });
  if (layerOn("show-tpo")) drawTpoRefs(ctx, snap, { left, right, y, lo, hi });

  candles.forEach((c, i) => {
    const x = xAt(i);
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
    if (layerOn("show-footprint") && slot >= 7) {
      ctx.fillStyle = c.delta >= 0 ? "#7ddeb0" : "#f0a0a8";
      ctx.font = "9px sans-serif";
      const label = String(c.delta);
      ctx.fillText(label, x - ctx.measureText(label).width / 2, Math.min(bottom - 2, y(c.low) + 11));
    }
  });

  const start = candles[0].start_ns;
  const end = candles.at(-1).start_ns + 15e9;

  if (layerOn("show-absorption")) {
    drawAbsorptionLayer(ctx, snap, { candles, start, end, xAt, y, right, left });
  }
  if (layerOn("show-big")) {
    (snap.big_trades || []).forEach((trade) => {
      if (trade.ts_event < start || trade.ts_event > end) return;
      const idx = candleIndex(candles, trade.ts_event);
      if (idx < 0) return;
      const x = xAt(idx);
      const yy = y(trade.price);
      const r = bubbleRadius(trade.size, 40, 80);
      ctx.beginPath();
      ctx.fillStyle = trade.side === "buy" ? "rgba(61,214,140,.85)" : "rgba(255,107,122,.85)";
      ctx.arc(x, yy, r, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillStyle = "#0d141c";
      ctx.font = "9px sans-serif";
      const txt = String(trade.size);
      ctx.fillText(txt, x - ctx.measureText(txt).width / 2, yy + 3);
      state.hits.push({
        x, y: yy, r: r + 3, kind: "big",
        title: `Big trade · ${trade.side}`,
        lines: [`${fmt(trade.price)} · ${trade.size} contracts`, fmtTs(trade.ts_event), trade.aggregated ? "Aggregated prints" : "Single print"],
      });
    });
  }
  if (layerOn("show-options")) {
    drawOptionsLayer(ctx, snap, { candles, start, end, xAt, y });
  }
}

function drawGexLines(ctx, snap, geom) {
  const { left, right, y, lo, hi } = geom;
  const inView = visibleGexLevels(snap, lo, hi);
  const offscreen = keyGexLevels(snap).filter((lvl) => lvl.price < lo || lvl.price > hi);
  const levels = inView.slice().sort((a, b) => b.price - a.price);
  const placed = [];
  offscreen.forEach((lvl) => {
    const above = lvl.price > hi;
    const yy = above ? 12 : (geom.bottom ? geom.bottom - 4 : 12);
    const style = gexStyle(lvl.kind);
    const text = `${lvl.label} ${above ? "↑" : "↓"}`;
    ctx.font = "10px sans-serif";
    const tw = ctx.measureText(text).width;
    const tx = Math.max(left + 4, right - tw - 8);
    ctx.fillStyle = "rgba(13,20,28,.9)";
    ctx.fillRect(tx - 3, yy - 10, tw + 6, 13);
    ctx.fillStyle = style.color;
    ctx.fillText(text, tx, yy);
    placed.push(yy);
  });
  levels.forEach((lvl) => {
    const yy = y(lvl.price);
    const style = gexStyle(lvl.kind);
    ctx.save();
    ctx.strokeStyle = style.color;
    ctx.lineWidth = style.width;
    ctx.setLineDash(style.dash);
    ctx.globalAlpha = lvl.kind === "major" ? 0.7 : 0.95;
    ctx.beginPath();
    ctx.moveTo(left, yy);
    ctx.lineTo(right, yy);
    ctx.stroke();
    ctx.restore();

    const text = lvl.label || `${lvl.kind} · ${fmt(lvl.price, 0)}`;
    ctx.font = "10px sans-serif";
    const tw = ctx.measureText(text).width;
    let labelY = yy - 3;
    for (const prev of placed) {
      if (Math.abs(labelY - prev) < 13) labelY = prev + 13;
    }
    placed.push(labelY);
    const tx = Math.max(left + 4, right - tw - 8);
    ctx.fillStyle = "rgba(13,20,28,.88)";
    ctx.fillRect(tx - 3, labelY - 10, tw + 6, 13);
    ctx.fillStyle = style.color;
    ctx.fillText(text, tx, labelY);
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

function gexStyle(kind) {
  if (kind === "call_wall") return { color: "#3dd68c", width: 1.6, dash: [] };
  if (kind === "put_wall") return { color: "#ff6b7a", width: 1.6, dash: [] };
  if (kind === "gamma_flip") return { color: "#f5d76e", width: 1.4, dash: [6, 4] };
  return { color: "#7f93ab", width: 1, dash: [2, 4] };
}

function placeLeftLabels(items) {
  const placed = [];
  items
    .slice()
    .sort((a, b) => a.y - b.y)
    .forEach((item) => {
      let y = item.y;
      for (const prev of placed) {
        if (Math.abs(y - prev) < 12) y = prev + 12;
      }
      placed.push(y);
      item.labelY = y;
    });
  return items;
}

function drawProfileRefs(ctx, snap, geom) {
  const vp = snap.volume_profile;
  if (!vp) return;
  const marks = [
    [vp.poc, "#f5d76e", `POC ${fmt(vp.poc)}`],
    [vp.vah, "#5aa7ff", `VAH ${fmt(vp.vah)}`],
    [vp.val, "#5aa7ff", `VAL ${fmt(vp.val)}`],
  ];
  const items = [];
  marks.forEach(([px, color, label]) => {
    if (px < geom.lo || px > geom.hi) return;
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
    items.push({ y: yy - 3, color, label });
  });
  placeLeftLabels(items).forEach((item) => {
    ctx.fillStyle = item.color;
    ctx.font = "10px sans-serif";
    ctx.fillText(item.label, geom.left + 4, item.labelY);
  });
}

function drawTpoRefs(ctx, snap, geom) {
  const tpo = snap.tpo;
  if (!tpo) return;
  const items = [];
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
    items.push({ y: yy + 11, color: "#9ad0ff", label });
  });
  placeLeftLabels(items).forEach((item) => {
    ctx.fillStyle = item.color;
    ctx.font = "10px sans-serif";
    ctx.fillText(item.label, geom.left + 4, item.labelY);
  });
}

function drawAbsorptionLayer(ctx, snap, geom) {
  const { candles, start, end, xAt, y, right } = geom;
  const linked = snap.sweep_absorptions || [];
  const linkedKeys = new Set(linked.map((e) => `${Math.round(e.price * 100)}:${e.aggressor}`));

  linked.forEach((ev) => {
    if (ev.ts_event < start - 15e9 || ev.sweep_ts > end) return;
    const idx = candleIndex(candles, ev.ts_event);
    if (idx < 0) return;
    const x = xAt(idx);
    const yy = y(ev.price);
    const buyer = ev.absorbed_side === "buyer";
    const color = buyer ? "#3dd68c" : "#ff6b7a";
    const zoneEndTs = ev.mitigated && ev.zone_end_ns ? ev.zone_end_ns : candles.at(-1).start_ns + 15e9;
    const endIdx = Math.max(idx, candleIndex(candles, Math.min(zoneEndTs, end)));
    const x2 = xAt(Math.max(idx, endIdx));
    ctx.fillStyle = buyer ? "rgba(61,214,140,.10)" : "rgba(255,107,122,.10)";
    ctx.fillRect(x, yy - 5, Math.max(8, x2 - x), 10);
    ctx.strokeStyle = color;
    ctx.globalAlpha = 0.45;
    ctx.beginPath();
    ctx.moveTo(x, yy);
    ctx.lineTo(Math.min(right, x2), yy);
    ctx.stroke();
    ctx.globalAlpha = 1;
    const r = bubbleRadius(ev.absorbed_contracts, 20, 60);
    ctx.beginPath();
    ctx.fillStyle = color;
    ctx.arc(x, yy, r, 0, Math.PI * 2);
    ctx.fill();
    ctx.strokeStyle = "#0d141c";
    ctx.lineWidth = 1.5;
    ctx.stroke();
    ctx.fillStyle = "#0d141c";
    ctx.font = "9px sans-serif";
    const txt = String(ev.absorbed_contracts);
    ctx.fillText(txt, x - ctx.measureText(txt).width / 2, yy + 3);
    state.hits.push({
      x, y: yy, r: r + 4, kind: "sweep-absorb",
      title: `${buyer ? "Buyer" : "Seller"} absorption`,
      lines: [
        `Swept ${fmt(ev.start_price)} → ${fmt(ev.end_price)} · ${ev.levels_swept} levels`,
        `Absorbed ${ev.absorbed_contracts} contracts · ${ev.aggressor} aggressor`,
        `${ev.mode}${ev.reloaded ? " · reload" : ""}${ev.iceberg ? " · iceberg" : ""}`,
        `${fmtTs(ev.sweep_ts)} → ${fmtTs(ev.ts_event)}${ev.mitigated ? " · mitigated" : " · zone active"}`,
      ],
    });
  });

  (snap.absorptions || []).forEach((ev) => {
    if (ev.from_sweep) return;
    const key = `${Math.round(ev.price * 100)}:${ev.aggressor}`;
    if (linkedKeys.has(key) && linked.some((s) => Math.abs(s.price - ev.price) < 1e-9 && Math.abs(s.ts_event - ev.ts_event) < 3e9)) return;
    if (ev.ts_event < start || ev.ts_event > end) return;
    const idx = candleIndex(candles, ev.ts_event);
    if (idx < 0) return;
    const x = xAt(idx);
    const yy = y(ev.price);
    const buyer = ev.aggressor === "sell";
    const color = buyer ? "#3dd68c" : "#ff6b7a";
    const r = bubbleRadius(ev.aggressive_volume, 25, 60);
    ctx.beginPath();
    ctx.fillStyle = color;
    ctx.arc(x, yy, r, 0, Math.PI * 2);
    ctx.fill();
    state.hits.push({
      x, y: yy, r: r + 3, kind: "absorb",
      title: `${buyer ? "Buyer" : "Seller"} absorption`,
      lines: [
        `${fmt(ev.price)} · ${ev.aggressive_volume} contracts`,
        `${ev.mode}${ev.reloaded ? " · reload" : ""}${ev.iceberg ? " · iceberg" : ""}`,
        fmtTs(ev.ts_event),
      ],
    });
  });
}

function drawOptionsLayer(ctx, snap, geom) {
  const { candles, start, end, xAt, y } = geom;
  const prints = (snap.options_flow || []).filter((p) => p.notable !== false && (p.notable || p.block || p.sweep || (p.premium || 0) >= 25000));
  prints.forEach((p) => {
    if (p.ts_event < start || p.ts_event > end) return;
    const px = p.underlying_price ?? snap.last_price;
    if (px == null) return;
    const idx = candleIndex(candles, p.ts_event);
    if (idx < 0) return;
    const x = xAt(idx);
    const yy = y(px);
    const isCall = p.kind === "call";
    const bullish = (isCall && p.aggressor === "buy") || (!isCall && p.aggressor === "sell");
    ctx.save();
    ctx.translate(x, yy);
    ctx.fillStyle = isCall ? "#4fd2c2" : "#d28cff";
    ctx.strokeStyle = bullish ? "#3dd68c" : "#ff6b7a";
    ctx.lineWidth = 1.6;
    ctx.beginPath();
    if (isCall) {
      ctx.moveTo(0, -7);
      ctx.lineTo(6, 5);
      ctx.lineTo(-6, 5);
    } else {
      ctx.moveTo(0, 7);
      ctx.lineTo(6, -5);
      ctx.lineTo(-6, -5);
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
      x, y: yy, r: 10, kind: "option", strike: p.strike,
      title: `${p.symbol} · ${p.sweep ? "sweep" : p.block ? "block" : "print"}`,
      lines: [
        `${fmt(p.strike, 0)}${cp} · ${fmtExpiry(p.expiration_ns)} · ${p.size} lots`,
        `${p.aggressor} · ${p.classification} · prem ${fmt(p.premium, 0)}`,
        `Underlying ${fmt(px)} · ${fmtTs(p.ts_event)}`,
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

function onChartMove(ev) {
  const canvas = $("chart");
  const tip = $("chart-tooltip");
  if (!state.snapshot) return;
  const rect = canvas.getBoundingClientRect();
  const mx = ev.clientX - rect.left;
  const my = ev.clientY - rect.top;
  const hit = hitAt(mx, my);
  const nextStrike = hit?.kind === "option" ? hit.strike : null;
  if (nextStrike !== state.hoverStrike) {
    state.hoverStrike = nextStrike;
    drawChart(state.snapshot);
  }
  if (!hit) {
    tip.classList.add("hidden");
    return;
  }
  tip.classList.remove("hidden");
  tip.innerHTML = `<b>${hit.title}</b>${hit.lines.map((line) => `<div>${line}</div>`).join("")}`;
  const left = Math.min(rect.width - 220, Math.max(8, mx + 12));
  const top = Math.min(rect.height - 90, Math.max(8, my + 12));
  tip.style.left = `${left}px`;
  tip.style.top = `${top}px`;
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
  host.parentElement.querySelector(".footprint-head").style.display = layerOn("show-footprint") ? "" : "none";
  host.style.display = layerOn("show-footprint") ? "" : "none";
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

  const linked = (snap.sweep_absorptions || []).slice().reverse().slice(0, 20).map((s) =>
    `<div class="row"><span>${fmtTs(s.ts_event)}</span><span class="${s.absorbed_side === "buyer" ? "buy" : "sell"}">sweep absorbed @ ${fmt(s.price)} · ${s.levels_swept} lvls · ${s.absorbed_contracts}${s.mitigated ? " · mitigated" : ""}</span><span>${s.absorbed_side}</span></div>`
  );
  const clusters = (snap.absorptions || []).slice().reverse().slice(0, 20).map((s) =>
    `<div class="row"><span>${fmtTs(s.ts_event)}</span><span class="${sideClass(s.aggressor)}">${s.mode} @ ${fmt(s.price)} · ${s.aggressive_volume}${s.iceberg ? " · iceberg" : ""}${s.reloaded ? " · reload" : ""}</span><span>${s.aggressor}</span></div>`
  );
  $("absorptions").innerHTML = [...linked, ...clusters].join("") || `<div class="row"><span></span><span>No absorption yet</span><span></span></div>`;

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
    if (snap.candles.length > 800) snap.candles.shift();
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
    if (!msg.data || state.mode !== "live") return;
    state.source = msg.source || state.source;
    if (msg.data.root && msg.data.root !== state.symbol) {
      loadSnapshot().catch(() => {});
      return;
    }
    applySnapshot(msg.data, msg.note);
  };
  ws.onclose = () => {
    if (!state.staticMode) setTimeout(connectWs, 1500);
  };
  ws.onerror = () => ws.close();
}

function redraw() {
  if (state.snapshot) applySnapshot(state.snapshot, $("banner").textContent);
}

$("symbol").onchange = async (e) => {
  state.symbol = e.target.value;
  state.liveSnap = null;
  state.liveStep = 0;
  await loadSnapshot();
  if (state.staticMode && state.mode === "live") startStaticLive();
};
setInterval(() => {
  if (state.mode === "live" && !state.staticMode) loadSnapshot().catch(() => {});
}, 1000);
$("mode-hist").onclick = () => setMode("historical");
$("mode-live").onclick = () => setMode("live");
["show-footprint", "show-absorption", "show-options", "show-gex", "show-big", "show-vp", "show-tpo"].forEach((id) => {
  $(id).onchange = redraw;
});
$("chart").addEventListener("mousemove", onChartMove);
$("chart").addEventListener("mouseleave", () => {
  $("chart-tooltip").classList.add("hidden");
  if (state.hoverStrike != null) {
    state.hoverStrike = null;
    if (state.snapshot) drawChart(state.snapshot);
  }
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
  resizeTimer = setTimeout(redraw, 120);
});

detectBackend()
  .then(() => loadSnapshot())
  .then(() => connectWs())
  .catch((err) => { $("banner").textContent = String(err); });
setInterval(() => {
  if (state.mode === "historical" && !state.staticMode) loadSnapshot().catch(() => {});
}, 8000);
