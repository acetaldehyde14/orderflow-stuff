/* MotiveWave-style Volume Imprint drawing and client-side tick grouping. */

const IMPRINT_READABLE_BARS = 18;
const TICK_INTERVALS = [1, 2, 4, 8, 16];

const imprintState = {
  type: "off",
  tick: "auto",
  ocBar: true,
  nakedPoc: true,
  valueArea: true,
  imbalances: true,
  stacked: true,
  absorption: true,
  summary: "ladder",
  summarySpan: "visible",
  totals: true,
  imbalancePct: 300,
  deltaFilter: 10,
  absorptionTicks: 2,
  stackLen: 3,
  vaPct: 70,
};

function imprintActive() {
  return imprintState.type && imprintState.type !== "off";
}

function imprintTickSize(snap) {
  return snap?.volume_profile?.tick_size
    || snap?.symbols?.find((s) => s.root === snap.root)?.tick_size
    || 0.25;
}

function footprintLevels(candle) {
  return footprintLevelsFromRows(candle);
}

function bucketFootprint(levels, tickSize, interval) {
  const step = Math.max(1, interval | 0);
  if (step === 1) {
    return levels.map((lvl) => ({
      ...lvl,
      volume: (lvl.bid_volume || 0) + (lvl.ask_volume || 0),
      delta: (lvl.ask_volume || 0) - (lvl.bid_volume || 0),
    }));
  }
  const grouped = new Map();
  levels.forEach((lvl) => {
    const ticks = Math.round(lvl.price / tickSize);
    const bucket = Math.floor(ticks / step) * step;
    const cur = grouped.get(bucket) || { bid: 0, ask: 0 };
    cur.bid += lvl.bid_volume || 0;
    cur.ask += lvl.ask_volume || 0;
    grouped.set(bucket, cur);
  });
  return [...grouped.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([bucket, vol]) => ({
      price: bucket * tickSize,
      bid_volume: vol.bid,
      ask_volume: vol.ask,
      volume: vol.bid + vol.ask,
      delta: vol.ask - vol.bid,
      buy_imbalance: false,
      sell_imbalance: false,
      high_volume_node: false,
    }));
}

function autoTickInterval(tickSize, lo, hi, plotH) {
  const span = Math.max(hi - lo, tickSize);
  const ticks = span / tickSize;
  const pxPerTick = plotH / Math.max(ticks, 1);
  for (const n of TICK_INTERVALS) {
    if (pxPerTick * n >= 11) return n;
  }
  return 16;
}

function resolvedTickInterval(snap, lo, hi, plotH) {
  if (imprintState.tick !== "auto") return Number(imprintState.tick) || 1;
  return autoTickInterval(imprintTickSize(snap), lo, hi, plotH);
}

function valueAreaRange(levels, fraction) {
  if (!levels.length) return null;
  const weights = levels.map((lvl) => lvl.volume ?? ((lvl.bid_volume || 0) + (lvl.ask_volume || 0)));
  const total = weights.reduce((a, b) => a + b, 0);
  if (total <= 0) return null;
  const mid = (weights.length - 1) / 2;
  let poc = 0;
  for (let i = 1; i < weights.length; i++) {
    if (weights[i] > weights[poc] + 1e-9
      || (Math.abs(weights[i] - weights[poc]) <= 1e-9 && Math.abs(i - mid) < Math.abs(poc - mid))) {
      poc = i;
    }
  }
  const target = total * fraction;
  let lo = poc;
  let hi = poc;
  let covered = weights[poc];
  while (covered + 1e-9 < target && (lo > 0 || hi + 1 < weights.length)) {
    const up = hi + 1 < weights.length ? weights[hi + 1] : -1;
    const down = lo > 0 ? weights[lo - 1] : -1;
    if (up > down) {
      hi += 1;
      covered += weights[hi];
    } else if (down > up) {
      lo -= 1;
      covered += weights[lo];
    } else if (up >= 0 && down >= 0) {
      hi += 1;
      lo -= 1;
      covered += weights[hi] + weights[lo];
    } else if (up >= 0) {
      hi += 1;
      covered += weights[hi];
    } else {
      lo -= 1;
      covered += weights[lo];
    }
  }
  return { poc, vah: hi, val: lo, pocPrice: levels[poc].price, vahPrice: levels[hi].price, valPrice: levels[lo].price };
}

function markImbalances(levels, interval, tick = 0.25) {
  const ratio = Math.max(1, imprintState.imbalancePct / 100);
  const filter = Math.max(0, imprintState.deltaFilter);
  const byPrice = new Map(levels.map(lvl => [Math.round(lvl.price / tick), lvl]));
  levels.forEach((lvl) => {
    const index = Math.round(lvl.price / tick);
    const below = byPrice.get(index - interval);
    const above = byPrice.get(index + interval);
    const ask = lvl.ask_volume || 0;
    const bid = lvl.bid_volume || 0;
    const bidBelow = below ? (below.bid_volume || 0) : 0;
    const askAbove = above ? (above.ask_volume || 0) : 0;
    lvl.buy_imbalance = bidBelow > 0 && ask >= ratio * bidBelow && Math.abs(ask - bidBelow) >= filter;
    lvl.sell_imbalance = askAbove > 0 && bid >= ratio * askAbove && Math.abs(bid - askAbove) >= filter;

  });
  return levels;
}

function stackedZones(levels, buy, step = 0.25, minLength = imprintState.stackLen) {
  const zones = [];
  let start = null;
  for (let i = 0; i < levels.length; i++) {
    if (start != null && Math.abs(levels[i].price - levels[i - 1].price - step) > 1e-8) {
      if (i - start >= minLength) zones.push({ lo: levels[start].price, hi: levels[i - 1].price, buy });
      start = null;
    }
    const hit = buy ? levels[i].buy_imbalance : levels[i].sell_imbalance;
    if (hit) {
      if (start == null) start = i;
    } else if (start != null) {
      if (i - start >= minLength) zones.push({ lo: levels[start].price, hi: levels[i - 1].price, buy });
      start = null;
    }
  }
  if (start != null && levels.length - start >= minLength) {
    zones.push({ lo: levels[start].price, hi: levels[levels.length - 1].price, buy });
  }
  return zones;
}

function absorptionAt(candle, lvl, tickSize) {
  const reverse = imprintState.absorptionTicks * tickSize;
  if (lvl.buy_imbalance && candle.close <= lvl.price - reverse) return "buy";
  if (lvl.sell_imbalance && candle.close >= lvl.price + reverse) return "sell";
  return null;
}

const imprintPrepCache = new WeakMap();

function preparedBars(snap, candles, i0, i1, interval) {
  const tick = imprintTickSize(snap);
  const out = [];
  const stamp = `${imprintState.deltaFilter}:${interval}:${tick}:${imprintState.imbalancePct}:${imprintState.vaPct}:${imprintState.imbalances ? 1 : 0}`;
  for (let i = i0; i <= i1; i++) {
    const candle = candles[i];
    let prepared = imprintPrepCache.get(candle);
    if (!prepared || prepared.stamp !== stamp || prepared.volume !== candle.volume || prepared.fp !== candle.footprint) {
      const bucketed = bucketFootprint(footprintLevels(candle), tick, interval);
      const levels = imprintState.imbalances
        ? markImbalances(bucketed, interval, tick)
        : bucketed;
      const va = valueAreaRange(levels, imprintState.vaPct / 100);
      const maxAbs = levels.reduce((m, lvl) => Math.max(m, Math.abs(lvl.delta)), 1);
      const maxVol = levels.reduce((m, lvl) => Math.max(m, lvl.volume), 1);
      prepared = { levels, va, maxAbs, maxVol, tick, stamp, interval, volume: candle.volume, fp: candle.footprint };
      imprintPrepCache.set(candle, prepared);
    }
    out.push({ i, candle, ...prepared });
  }
  return out;
}

function shadeForDelta(delta, maxAbs) {
  const t = Math.min(1, Math.abs(delta) / Math.max(1, maxAbs));
  const alpha = 0.12 + t * 0.55;
  if (delta > 0) return `rgba(45, 196, 168, ${alpha})`;
  if (delta < 0) return `rgba(214, 64, 86, ${alpha})`;
  return "rgba(36, 50, 68, 0.35)";
}

function rowHeight(y, price, tickSize, interval) {
  const y1 = y(price);
  const y2 = y(price + tickSize * interval);
  return Math.max(1, Math.abs(y1 - y2));
}

function drawOcStrip(ctx, candle, geom) {
  const { x, y, slot } = geom;
  const up = candle.close >= candle.open;
  const stripW = Math.max(2, Math.min(5, slot * 0.08));
  const left = x - slot * 0.46;
  ctx.strokeStyle = up ? "#3dd68c" : "#ff6b7a";
  ctx.beginPath();
  ctx.moveTo(left + stripW / 2, y(candle.high));
  ctx.lineTo(left + stripW / 2, y(candle.low));
  ctx.stroke();
  const topBody = y(Math.max(candle.open, candle.close));
  const botBody = y(Math.min(candle.open, candle.close));
  ctx.fillStyle = up ? "#1f8f5a" : "#a33b48";
  ctx.fillRect(left, topBody, stripW, Math.max(1, botBody - topBody));
}

function drawImprintBar(ctx, prepared, geom, interval, showText, maxAbsVisible) {
  const { candle, levels, va, maxVol } = prepared;
  const { x, y, slot, tickSize } = geom;
  const type = imprintState.type;
  const cellW = Math.max(8, slot * (imprintState.ocBar ? 0.78 : 0.9));
  const cellLeft = x - cellW / 2 + (imprintState.ocBar ? slot * 0.06 : 0);
  const rhBase = rowHeight(y, levels[0]?.price || candle.close, tickSize, interval);

  if (imprintState.ocBar) drawOcStrip(ctx, candle, geom);

  levels.forEach((lvl, idx) => {
    const yy = y(lvl.price + tickSize * interval * 0.5);
    const rh = Math.max(1.2, rhBase - 0.6);
    const top = yy - rh / 2;
    const inVa = va && idx >= va.val && idx <= va.vah;
    const isPoc = va && idx === va.poc;
    ctx.fillStyle = shadeForDelta(lvl.delta, maxAbsVisible || prepared.maxAbs);
    ctx.fillRect(cellLeft, top, cellW, rh);

    if (type === "profile" || type === "ladder") {
      if (type === "profile") {
        const bidW = (lvl.bid_volume / maxVol) * cellW * 0.5;
        const askW = (lvl.ask_volume / maxVol) * cellW * 0.5;
        ctx.fillStyle = inVa && imprintState.valueArea ? "rgba(90,167,255,.28)" : "rgba(163,59,72,.85)";
        ctx.fillRect(cellLeft, top, bidW, rh);
        ctx.fillStyle = inVa && imprintState.valueArea ? "rgba(61,214,140,.35)" : "rgba(31,143,90,.9)";
        ctx.fillRect(cellLeft + cellW - askW, top, askW, rh);
      } else {
        const mid = cellLeft + cellW / 2;
        const bidW = (lvl.bid_volume / maxVol) * (cellW / 2 - 1);
        const askW = (lvl.ask_volume / maxVol) * (cellW / 2 - 1);
        ctx.fillStyle = "rgba(214,64,86,.82)";
        ctx.fillRect(mid - bidW, top, bidW, rh);
        ctx.fillStyle = "rgba(45,196,168,.82)";
        ctx.fillRect(mid, top, askW, rh);
      }
    }

    if (imprintState.valueArea && inVa && (type === "profile" || type === "ladder" || type === "bidask")) {
      ctx.strokeStyle = "rgba(90,167,255,.55)";
      ctx.strokeRect(cellLeft + 0.5, top + 0.5, cellW - 1, Math.max(1, rh - 1));
    }
    if (isPoc) {
      ctx.strokeStyle = "#f5d76e";
      ctx.lineWidth = 1.4;
      ctx.strokeRect(cellLeft + 0.5, top + 0.5, cellW - 1, Math.max(1, rh - 1));
      ctx.lineWidth = 1;
    }

    const absorbed = imprintState.absorption ? absorptionAt(candle, lvl, tickSize) : null;
    if (absorbed) {
      ctx.strokeStyle = absorbed === "buy" ? "#3dd68c" : "#ff6b7a";
      ctx.lineWidth = 1.6;
      ctx.strokeRect(cellLeft + 1, top + 1, cellW - 2, Math.max(1, rh - 2));
      ctx.lineWidth = 1;
    }

    if (!showText || rh < 9 || cellW < 28) return;
    ctx.font = imprintState.imbalances && (lvl.buy_imbalance || lvl.sell_imbalance) ? "bold 10px sans-serif" : "10px sans-serif";
    ctx.textBaseline = "middle";
    if (type === "bidask") {
      const bidTxt = String(lvl.bid_volume);
      const askTxt = String(lvl.ask_volume);
      ctx.fillStyle = imprintState.imbalances && lvl.sell_imbalance ? "#ff8aa0" : "#e7eef7";
      ctx.fillText(bidTxt, cellLeft + 3, yy);
      ctx.fillStyle = "#8ea0b5";
      const mid = cellLeft + cellW / 2;
      ctx.fillText("×", mid - 3, yy);
      ctx.fillStyle = imprintState.imbalances && lvl.buy_imbalance ? "#7ddeb0" : "#e7eef7";
      const askW = ctx.measureText(askTxt).width;
      ctx.fillText(askTxt, cellLeft + cellW - askW - 3, yy);
    } else if (type === "delta") {
      const txt = String(lvl.delta);
      ctx.fillStyle = lvl.delta >= 0 ? "#d7fff4" : "#ffd6dc";
      ctx.fillText(txt, cellLeft + cellW / 2 - ctx.measureText(txt).width / 2, yy);
    } else if (type === "volume") {
      const txt = String(lvl.volume);
      ctx.fillStyle = "#e7eef7";
      ctx.fillText(txt, cellLeft + cellW / 2 - ctx.measureText(txt).width / 2, yy);
    } else if ((type === "ladder" || type === "profile") && cellW >= 46 && rh >= 11) {
      ctx.fillStyle = "#d5deea";
      const txt = type === "ladder" ? `${lvl.bid_volume} ${lvl.ask_volume}` : String(lvl.volume);
      ctx.fillText(txt, cellLeft + 3, yy);
    }
    ctx.textBaseline = "alphabetic";
  });
}

function drawNakedPocs(ctx, bars, candles, geom) {
  if (!imprintState.nakedPoc || geom.slot < 10) return;
  const { xAt, y, right, left } = geom;
  bars.forEach((bar) => {
    if (!bar.va) return;
    const poc = bar.va.pocPrice;
    let endIdx = candles.length - 1;
    for (let j = bar.i + 1; j < candles.length; j++) {
      if (candles[j].low <= poc && candles[j].high >= poc) {
        endIdx = j;
        break;
      }
    }
    const x1 = xAt(bar.i);
    const x2 = endIdx === candles.length - 1 && !(candles[endIdx].low <= poc && candles[endIdx].high >= poc)
      ? right
      : xAt(endIdx);
    if (x2 < left || x1 > right) return;
    const yy = y(poc);
    ctx.save();
    ctx.strokeStyle = "rgba(245,215,110,.8)";
    ctx.setLineDash([3, 3]);
    ctx.beginPath();
    ctx.moveTo(Math.max(left, x1), yy);
    ctx.lineTo(Math.min(right, x2), yy);
    ctx.stroke();
    ctx.restore();
    if (x2 >= right - 2 && geom.slot >= 28) {
      ctx.fillStyle = "#f5d76e";
      ctx.font = "9px sans-serif";
      const label = fmt(poc);
      const tx = Math.min(right - ctx.measureText(label).width - 4, Math.max(left + 4, x1 + 4));
      const clash = (geom.pocLabels || []).some((prev) => Math.abs(prev - yy) < 11);
      if (!clash) {
        ctx.fillText(label, tx, yy - 3);
        geom.pocLabels = geom.pocLabels || [];
        geom.pocLabels.push(yy);
      }
    }
  });
}

function drawStackedZones(ctx, bars, candles, geom) {
  if (!imprintState.stacked) return;
  const { xAt, y, right } = geom;
  bars.forEach((bar) => {
    const zones = [...stackedZones(bar.levels, true, bar.interval * bar.tick), ...stackedZones(bar.levels, false, bar.interval * bar.tick)];
    zones.forEach((zone) => {
      let end = candles.length - 1;
      for (let j = bar.i + 1; j < candles.length; j++) {
        const tested = zone.buy
          ? candles[j].low <= zone.hi
          : candles[j].high >= zone.lo;
        if (tested) {
          end = j;
          break;
        }
      }
      const x1 = xAt(bar.i);
      const x2 = xAt(end);
      const yHi = y(zone.hi);
      const yLo = y(zone.lo);
      ctx.fillStyle = zone.buy ? "rgba(61,214,140,.10)" : "rgba(255,107,122,.10)";
      ctx.fillRect(x1, yHi, Math.max(6, Math.min(right, x2) - x1), Math.max(2, yLo - yHi));
    });
  });
}

let summaryCache = null;
function summaryLevels(snap, candles, geom, interval) {
  const key = `${geom.start}|${geom.count}|${interval}|${candles.length}|${candles.at(-1)?.start_ns}|${imprintState.summarySpan}|${state.dataRevision}`;
  if (summaryCache?.key === key) return summaryCache.levels;
  const levels = computeSummaryLevels(snap, candles, geom, interval);
  summaryCache = { key, levels };
  return levels;
}
function computeSummaryLevels(snap, candles, geom, interval) {
  const tick = imprintTickSize(snap);
  const i0 = Math.max(0, Math.floor(geom.start));
  const i1 = Math.min(candles.length - 1, Math.ceil(geom.start + geom.count) - 1);
  let from = i0;
  let to = i1;
  if (imprintState.summarySpan === "session" && candles.length) {
    const lastKey = typeof nySessionKey === "function" ? nySessionKey(candles[i1].start_ns) : nyParts(candles[i1].start_ns).dateKey;
    from = i1;
    while (from > 0 && (typeof nySessionKey === "function" ? nySessionKey(candles[from - 1].start_ns) : nyParts(candles[from - 1].start_ns).dateKey) === lastKey) from -= 1;
    to = i1;
  }
  const acc = new Map();
  for (let i = from; i <= to; i++) {
    bucketFootprint(footprintLevels(candles[i]), tick, interval).forEach((lvl) => {
      const key = Math.round(lvl.price * 1e6);
      const cur = acc.get(key) || { price: lvl.price, bid_volume: 0, ask_volume: 0 };
      cur.bid_volume += lvl.bid_volume;
      cur.ask_volume += lvl.ask_volume;
      acc.set(key, cur);
    });
  }
  return [...acc.values()]
    .sort((a, b) => a.price - b.price)
    .map((lvl) => ({ ...lvl, volume: lvl.bid_volume + lvl.ask_volume, delta: lvl.ask_volume - lvl.bid_volume }));
}

function drawSummaryProfile(ctx, snap, candles, geom, interval) {
  if (!imprintActive() || imprintState.summary === "off") return;
  const levels = summaryLevels(snap, candles, geom, interval);
  if (!levels.length) return;
  const va = valueAreaRange(levels, imprintState.vaPct / 100);
  const maxVol = levels.reduce((m, l) => Math.max(m, l.volume), 1);
  const maxAbs = levels.reduce((m, l) => Math.max(m, Math.abs(l.delta)), 1);
  const left = geom.right + 4;
  const width = geom.summaryW - 8;
  const tick = imprintTickSize(snap);
  levels.forEach((lvl, idx) => {
    const rh = Math.max(1.2, rowHeight(geom.y, lvl.price, tick, interval) - 0.5);
    const yy = geom.y(lvl.price + tick * interval * 0.5);
    const top = yy - rh / 2;
    ctx.fillStyle = shadeForDelta(lvl.delta, maxAbs);
    ctx.fillRect(left, top, width, rh);
    if (imprintState.summary === "ladder") {
      const mid = left + width / 2;
      const bidW = (lvl.bid_volume / maxVol) * (width / 2 - 1);
      const askW = (lvl.ask_volume / maxVol) * (width / 2 - 1);
      ctx.fillStyle = "rgba(214,64,86,.85)";
      ctx.fillRect(mid - bidW, top, bidW, rh);
      ctx.fillStyle = "rgba(45,196,168,.85)";
      ctx.fillRect(mid, top, askW, rh);
    } else {
      const bidW = (lvl.bid_volume / maxVol) * width;
      const askW = (lvl.ask_volume / maxVol) * width;
      ctx.fillStyle = "rgba(163,59,72,.85)";
      ctx.fillRect(left, top, bidW, rh);
      ctx.fillStyle = "rgba(31,143,90,.9)";
      ctx.fillRect(left + bidW, top, askW, rh);
    }
    if (va && idx >= va.val && idx <= va.vah) {
      ctx.strokeStyle = "rgba(90,167,255,.5)";
      ctx.strokeRect(left + 0.5, top + 0.5, width - 1, Math.max(1, rh - 1));
    }
    if (va && idx === va.poc) {
      ctx.strokeStyle = "#f5d76e";
      ctx.strokeRect(left + 0.5, top + 0.5, width - 1, Math.max(1, rh - 1));
    }
  });
  if (va) {
    ctx.strokeStyle = "#5aa7ff";
    ctx.setLineDash([2, 3]);
    [va.vahPrice, va.valPrice].forEach((px) => {
      const yy = geom.y(px);
      ctx.beginPath();
      ctx.moveTo(left, yy);
      ctx.lineTo(left + width, yy);
      ctx.stroke();
    });
    ctx.setLineDash([]);
  }
}

function totalsRows(candles, i0, i1) {
  const rows = [];
  for (let i = i0; i <= i1; i++) {
    const c = candles[i];
    const levels = footprintLevels(c);
    const active = Math.max(1, levels.length);
    const vol = c.volume || 0;
    const delta = c.delta || 0;
    rows.push({
      i,
      vol,
      avap: vol / active,
      delta,
      cvd: c.cvd || 0,
      dpct: vol ? (delta / vol) * 100 : 0,
      min: c.min_delta ?? Math.min(0, delta),
      max: c.max_delta ?? Math.max(0, delta),
    });
  }
  return rows;
}

function drawTotalsTable(ctx, candles, geom) {
  if (!imprintActive() || !imprintState.totals) return;
  const i0 = Math.max(0, Math.floor(geom.start));
  const i1 = Math.min(candles.length - 1, Math.ceil(geom.start + geom.count) - 1);
  const rows = totalsRows(candles, i0, i1);
  if (!rows.length) return;
  const labels = [
    ["Vol", "vol", false],
    ["AVAP", "avap", false],
    ["Delta", "delta", true],
    ["Cum Δ", "cvd", true],
    ["Δ %", "dpct", true],
    ["Min Δ", "min", true],
    ["Max Δ", "max", true],
  ];
  const top = geom.bottom + 2;
  const rowH = Math.max(11, (geom.totalsH - 4) / labels.length);
  ctx.save();
  ctx.beginPath();
  ctx.rect(0, top, geom.right, geom.totalsH);
  ctx.clip();
  const maxAbs = {
    delta: rows.reduce((m, r) => Math.max(m, Math.abs(r.delta)), 1),
    cvd: rows.reduce((m, r) => Math.max(m, Math.abs(r.cvd)), 1),
    dpct: rows.reduce((m, r) => Math.max(m, Math.abs(r.dpct)), 1),
    min: rows.reduce((m, r) => Math.max(m, Math.abs(r.min)), 1),
    max: rows.reduce((m, r) => Math.max(m, Math.abs(r.max)), 1),
    vol: rows.reduce((m, r) => Math.max(m, r.vol), 1),
    avap: rows.reduce((m, r) => Math.max(m, r.avap), 1),
  };
  ctx.font = "9px sans-serif";
  labels.forEach((label, li) => {
    const y = top + li * rowH;
    ctx.fillStyle = "#8ea0b5";
    ctx.fillText(label[0], 4, y + rowH - 3);
    rows.forEach((row) => {
      const x = geom.xAt(row.i);
      const slot = geom.slot;
      if (x < geom.left - slot || x > geom.right + slot) return;
      const value = row[label[1]];
      const signed = label[2];
      const intensity = Math.min(1, Math.abs(value) / maxAbs[label[1]]);
      if (signed) {
        ctx.fillStyle = value >= 0
          ? `rgba(45,196,168,${0.12 + intensity * 0.5})`
          : `rgba(214,64,86,${0.12 + intensity * 0.5})`;
      } else {
        ctx.fillStyle = `rgba(90,167,255,${0.08 + intensity * 0.28})`;
      }
      ctx.fillRect(x - slot / 2 + 0.5, y, Math.max(1, slot - 1), rowH - 1);
      if (slot >= 22) {
        const txt = label[1] === "avap" || label[1] === "dpct" ? value.toFixed(label[1] === "dpct" ? 0 : 1) : String(Math.round(value));
        ctx.fillStyle = "#e7eef7";
        ctx.fillText(txt, x - ctx.measureText(txt).width / 2, y + rowH - 3);
      }
    });
  });
  ctx.restore();
}

function drawImprintLayer(ctx, snap, candles, geom) {
  const interval = resolvedTickInterval(snap, geom.lo, geom.hi, geom.bottom - geom.top);
  geom.tickInterval = interval;
  geom.tickSize = imprintTickSize(snap);
  const i0 = Math.max(0, Math.floor(geom.start) - 1);
  const i1 = Math.min(candles.length - 1, Math.ceil(geom.start + geom.count) + 1);
  const bars = preparedBars(snap, candles, i0, i1, interval);
  const maxAbsVisible = bars.reduce((max, bar) => Math.max(max, bar.maxAbs), 1);
  const showText = geom.slot >= 26;
  drawStackedZones(ctx, bars, candles, geom);
  bars.forEach((bar) => {
    const x = geom.xAt(bar.i);
    drawImprintBar(ctx, bar, { ...geom, x }, interval, showText, maxAbsVisible);
  });
  drawNakedPocs(ctx, bars.filter((b) => b.i >= Math.floor(geom.start) - 8), candles, geom);
  return interval;
}

function readImprintControls() {
  const type = $("imprint-type");
  if (!type) return;
  imprintState.type = type.value;
  imprintState.tick = $("imprint-ticks")?.value || "auto";
  imprintState.ocBar = $("imprint-oc") ? $("imprint-oc").checked : true;
  imprintState.nakedPoc = $("imprint-naked") ? $("imprint-naked").checked : true;
  imprintState.valueArea = $("imprint-va") ? $("imprint-va").checked : true;
  imprintState.imbalances = $("imprint-imb") ? $("imprint-imb").checked : true;
  imprintState.stacked = $("imprint-stack") ? $("imprint-stack").checked : true;
  imprintState.absorption = $("imprint-absorb") ? $("imprint-absorb").checked : true;
  imprintState.summary = $("imprint-summary")?.value || "off";
  imprintState.summarySpan = $("imprint-span")?.value || "visible";
  imprintState.totals = $("imprint-totals") ? $("imprint-totals").checked : true;
  imprintState.imbalancePct = Number($("imprint-pct")?.value || 300);
  imprintState.deltaFilter = Number($("imprint-filter")?.value || 10);
  imprintState.absorptionTicks = Number($("imprint-abs-ticks")?.value || 2);
}

function applyImprintQuery() {
  const q = new URLSearchParams(location.search);
  const type = q.get("imprint");
  if (type && $("imprint-type")) $("imprint-type").value = type;
  if (q.get("ticks") && $("imprint-ticks")) $("imprint-ticks").value = q.get("ticks");
  if (q.get("summary") && $("imprint-summary")) $("imprint-summary").value = q.get("summary");
  if (q.get("totals") === "0" && $("imprint-totals")) $("imprint-totals").checked = false;
  if (q.get("va") === "0" && $("imprint-va")) $("imprint-va").checked = false;
  readImprintControls();
}

function maybeZoomForImprint(prevType) {
  if (prevType !== "off" || !imprintActive()) return;
  ensureImprintViewport();
}

function ensureImprintViewport() {
  if (!imprintActive()) return;
  const candles = state.snapshot?.candles || [];
  if (!candles.length) return;
  if (visibleCount(candles) <= IMPRINT_READABLE_BARS) return;
  const count = Math.min(IMPRINT_READABLE_BARS, candles.length);
  state.view.count = count;
  state.view.autoFollow = true;
  state.view.start = Math.max(0, candles.length - count);
  state.view.startNs = candles[Math.floor(state.view.start)]?.start_ns ?? null;
  updateFollowButton();
}

function bindImprintControls() {
  applyImprintQuery();
  const ids = [
    "imprint-type", "imprint-ticks", "imprint-oc", "imprint-naked", "imprint-va",
    "imprint-imb", "imprint-stack", "imprint-absorb", "imprint-summary", "imprint-span",
    "imprint-totals", "imprint-pct", "imprint-filter", "imprint-abs-ticks",
  ];
  ids.forEach((id) => {
    const el = $(id);
    if (!el) return;
    el.addEventListener("change", () => {
      const prev = imprintState.type;
      readImprintControls();
      maybeZoomForImprint(prev);
      if (id === "imprint-pct") aggregateCache = null;
      if (state.snapshot && typeof scheduleDraw === "function") scheduleDraw();
      else if (state.snapshot) applySnapshot(state.snapshot, $("banner").textContent);
    });
  });
  const btn = $("imprint-settings-btn");
  const panel = $("imprint-settings");
  if (btn && panel) {
    btn.onclick = () => panel.classList.toggle("hidden");
  }
}
