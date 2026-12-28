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
  await page.waitForTimeout(4000);
  const title = await page.title();
  const last = await page.textContent("#last-price");
  await page.keyboard.press("?");
  await page.waitForTimeout(300);
  const helpHidden = await page.locator("#help-panel").evaluate((el) => el.classList.contains("hidden"));
  const chart = page.locator("#chart");
  await chart.waitFor({ state: "visible" });
  const box = await chart.boundingBox();
  if (box) await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.waitForTimeout(800);
  await browser.close();
  if (!title.includes("Flowline")) throw new Error("unexpected title: " + title);
  if (!last || last.trim() === "—") throw new Error("last price not loaded: " + last);
  if (helpHidden) throw new Error("? shortcut did not open help panel");
  const ignorable = errors.filter((e) => !/favicon|health|api\/|404/i.test(e));
  if (ignorable.length) throw new Error(ignorable.join(" | "));
  console.log("ui-browser.cjs passed", { title, last, errorCount: errors.length });
})().catch((err) => {
  console.error(err);
  process.exit(1);
});