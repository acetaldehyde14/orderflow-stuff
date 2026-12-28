// node crates/flow-server/tests/ui-browser.cjs  (requires static server on :8092)
const { chromium } = require("playwright");

(async () => {
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push("pageerror:" + e));
  page.on("console", (msg) => {
    if (msg.type() === "error") errors.push("console:" + msg.text());
  });
  await page.goto("http://127.0.0.1:8092/", { waitUntil: "networkidle", timeout: 60000 });
  await page.waitForTimeout(3000);
  const title = await page.title();
  const lastNQ = await page.textContent("#last-price");
  if (!title.includes("Flowline")) throw new Error("unexpected title: " + title);
  if (!lastNQ || lastNQ.trim() === "—") throw new Error("last price not loaded: " + lastNQ);

  const openMenu = async (id) => {
    await page.evaluate((id) => {
      document.getElementById(id).closest("details").open = true;
    }, id);
    await page.waitForTimeout(100);
  };
  await openMenu("chart-type");
  await page.selectOption("#chart-type", "heikin");
  await page.check("#ind-sma");
  await page.waitForTimeout(400);

  const chart = page.locator("#chart");
  const box = await chart.boundingBox();
  if (!box) throw new Error("chart missing");
  await page.selectOption("#draw-tool", "hline");
  const y = box.y + box.height * 0.35;
  await page.mouse.move(box.x + box.width * 0.45, y);
  await page.mouse.down();
  await page.mouse.up();
  await page.waitForTimeout(200);

  await page.selectOption("#draw-tool", "pan");
  await openMenu("ws-save");
  await page.fill("#ws-name", "ui-smoke");
  await page.click("#ws-save");
  await page.waitForTimeout(300);

  await openMenu("chart-type");
  await page.selectOption("#chart-type", "candle");
  await page.uncheck("#ind-sma");
  await openMenu("ws-load");
  await page.click("#ws-load");
  await page.waitForTimeout(600);
  const chartAfterWs = await page.inputValue("#chart-type");
  if (chartAfterWs !== "heikin") throw new Error("workspace did not restore chart type: " + chartAfterWs);

  await page.selectOption("#alert-type", "price_above");
  await page.fill("#alert-level", "999999");
  await page.click("#alert-add");
  await page.fill("#alert-level", "");
  await page.click("#alert-add");
  const alertRows = await page.locator("#alert-list .alert-row").count();
  if (alertRows < 1) throw new Error("expected at least one alert after valid add");

  await page.selectOption("#symbol", "ES");
  await page.waitForTimeout(3500);
  const lastES = await page.textContent("#last-price");
  if (!lastES || lastES.trim() === "—") throw new Error("ES last price not loaded");

  await page.keyboard.press("?");
  await page.waitForTimeout(300);
  const helpHidden = await page.locator("#help-panel").evaluate((el) => el.classList.contains("hidden"));
  if (helpHidden) throw new Error("? shortcut did not open help panel");

  await browser.close();
  const ignorable = errors.filter((e) => !/favicon|health|api\/|404|orderflow/i.test(e));
  if (ignorable.length) throw new Error(ignorable.join(" | "));
  console.log("ui-browser.cjs passed", { title, lastNQ, lastES, alertRows });
})().catch((err) => {
  console.error(err);
  process.exit(1);
});