import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";
import {
  DEFAULT_BASE_URL,
  ean13ForIndex,
  installProbe,
  itemCode,
  loginContext,
  measureBarcodeRepeat,
  measureBarcodeScan,
  openCounter,
  probeSummary,
  readEnvFile,
  resetProbe,
} from "../lib/counter_bench.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "../../..");
const envFile = readEnvFile(path.join(repoRoot, "perf-suite/docker/.env"));
const fixtureMode = process.env.BENCH_FIXTURE === "1";
let baseUrl = process.env.BENCH_URL || DEFAULT_BASE_URL;
let password = process.env.BENCH_ADMIN_PASSWORD || process.env.ADMIN_PASSWORD || envFile.ADMIN_PASSWORD;
let fixture;

test.beforeAll(async () => {
  if (!fixtureMode) return;
  const { startCounterFixture } = await import("../lib/counter_fixture.mjs");
  fixture = await startCounterFixture({ appRoot: process.env.BENCH_FIXTURE_APP_ROOT });
  baseUrl = fixture.baseUrl;
  password = "fixture";
});

test.afterAll(async () => {
  await fixture?.close();
});

async function openAuthenticatedCounter(page, counterPath = "/khitmee_sales") {
  test.skip(!password, "BENCH_ADMIN_PASSWORD or perf-suite/docker/.env is required");
  await loginContext(page.context(), baseUrl, fixtureMode ? "fixture" : process.env.BENCH_ADMIN_USER || "Administrator", password);
  await openCounter(page, baseUrl, counterPath);
  await installProbe(page);
}

test.describe("cashier counter performance regressions", () => {
  test("counter static assets carry file-version cache keys", async ({ page }) => {
    await openAuthenticatedCounter(page);
    const scriptVersion = await page.locator('script[src*="counter_core.js"]').getAttribute("src");
    const styleVersion = await page.locator('link[href*="counter.css"]').getAttribute("href");
    for (const assetUrl of [scriptVersion, styleVersion]) {
      expect(assetUrl, "counter asset URL should be present").toBeTruthy();
      expect(new URL(assetUrl, baseUrl).searchParams.get("v"), "counter assets must bust browser cache when files change").toMatch(/^\d+$/);
    }
  });

  test("short screens show an F9 rejection while scanning", async ({ page }) => {
    test.skip(!fixtureMode, "Use the synthetic cashier for posting responses");
    await page.setViewportSize({ width: 360, height: 600 });
    await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", route => route.fulfill({
      status: 422,
      json: { message: { error: { message: "Check the payment" } } },
    }));
    await openAuthenticatedCounter(page);
    await measureBarcodeScan(page, ean13ForIndex(0), 0);
    await page.locator("#item-search").press("F9");
    await expect(page.locator("#status")).toHaveText("Check the payment");
    await expect(page.locator("#status")).toBeInViewport({ ratio: 1 });
  });

  test("narrow invoices keep scanned rows and quantity controls in view", async ({ page }) => {
    await page.setViewportSize({ width: 360, height: 600 });
    await openAuthenticatedCounter(page);
    await page.getByRole("button", { name: "Payment", exact: true }).click();
    await expect(page.locator("#payment-mode")).toBeFocused();
    await page.getByRole("button", { name: "Find item" }).click();
    await expect(page.locator("#item-search")).toBeFocused();
    for (let index = 0; index < 5; index++) {
      await measureBarcodeScan(page, ean13ForIndex(index), index);
    }
    const lines = page.locator("#lines-body tr");
    await expect(lines.last().locator(".line-amount")).toBeInViewport({ ratio: 1 });
    await expect(lines.last().locator(".line-qty")).toBeInViewport({ ratio: 1 });
    await measureBarcodeRepeat(page, ean13ForIndex(0), 0, 2);
    await expect(lines.first().getByRole("button", { name: "Increase quantity" })).toBeInViewport();
    await expect(page.locator("#line-count")).toHaveText("5");
    await expect(page.locator("#total-qty")).toHaveText("6");
    await expect(page.locator(".table-scroll")).toHaveJSProperty("scrollLeft", 0);
    expect(await page.locator(".table-scroll").evaluate(grid => grid.scrollWidth <= grid.clientWidth)).toBe(true);
  });

  test("exact barcode scan uses one bounded search request and adds the correct row", async ({ page }) => {
    await openAuthenticatedCounter(page);
    const apiRequests = [];
    page.on("request", (request) => {
      if (request.url().includes("/api/method/khitmee_ops.api.search.search_items")) apiRequests.push(request.url());
    });

    await measureBarcodeScan(page, ean13ForIndex(0), 0);

    await expect(page.locator("#lines-body tr")).toHaveCount(1);
    await expect(page.locator('#lines-body tr[data-index="0"] strong')).toHaveText(itemCode(0));
    expect(apiRequests, "exactly one item-search API call per scanner Enter").toHaveLength(1);
    const response = await page.evaluate(async (url) => {
      const result = await fetch(url, { credentials: "same-origin" });
      return result.json();
    }, apiRequests[0]);
    expect(response.message.items[0]).not.toHaveProperty("cost_rate");
    expect(response.message.items[0]).not.toHaveProperty("valuation_rate");
    expect(response.message.items[0]).not.toHaveProperty("supplier");
  });

  test("re-scanning the same barcode reuses a bounded fresh client cache entry", async ({ page }) => {
    await openAuthenticatedCounter(page);
    const apiRequests = [];
    page.on("request", (request) => {
      if (request.url().includes("/api/method/khitmee_ops.api.search.search_items")) apiRequests.push(request.url());
    });
    const barcode = ean13ForIndex(0);
    const input = page.locator("#item-search");

    // Deliver the scan and Enter in one browser task to keep runner stalls out of this cache test.
    const scan = () => input.evaluate((element, code) => {
      element.value = code;
      element.dispatchEvent(new Event("input", { bubbles: true }));
      element.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    }, barcode);
    await scan();
    await expect(page.locator("#lines-body tr")).toHaveCount(1);
    await scan();

    await expect(page.locator("#lines-body tr")).toHaveCount(1);
    await expect(page.locator('#lines-body tr[data-index="0"] input[data-action="qty"]')).toHaveValue("2");
    expect(apiRequests, "an immediate repeat scan of the same barcode should not repeat the item-search API call").toHaveLength(1);
  });


  for (const scans of [["111"], ["222"], ["111", "222"], ["222", "111"], ["333"], ["222", "222"]]) {
    test(`sales barcode ${scans.join(" then ")} preserves selling units through posting`, async ({ page }) => {
      test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
      const prices = { "111": ["Piece", 500], "222": ["Box", 4500], "333": ["Piece", 500] };
      await page.route("**/api/method/khitmee_ops.api.search.search_items?*", async (route) => {
        const params = new URL(route.request().url()).searchParams;
        const barcode = params.get("q");
        const [uom, rate] = prices[barcode];
        expect(params.get("match_barcode_uom")).toBe("1");
        await route.fulfill({ json: { message: { items: [{
          item_code: "PEN", item_name: "Pen", barcode, stock_uom: "Piece", uom, rate, actual_qty: 100,
        }] } } });
      });
      await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", (route) => route.fulfill({
        status: 422,
        json: { exc_type: "ValidationError", message: { error: { message: "Captured by test" } } },
      }));
      await openAuthenticatedCounter(page);

      const expected = [];
      for (const barcode of scans) {
        const [uom, rate] = prices[barcode];
        const index = expected.findIndex((item) => item.uom === uom);
        if (index >= 0) {
          expected[index].qty += 1;
          await measureBarcodeRepeat(page, barcode, index, expected[index].qty);
        } else {
          await measureBarcodeScan(page, barcode, expected.length);
          expected.push({ item_code: "PEN", uom, rate, qty: 1 });
        }
      }

      const rows = page.locator("#lines-body tr");
      await expect(rows).toHaveCount(expected.length);
      await expect(rows.locator(".line-uom")).toHaveText(expected.map(({ uom }) => uom));
      const amounts = expected.map(({ qty, rate }) => qty * rate);
      const total = amounts.reduce((sum, amount) => sum + amount, 0);
      const shown = await page.evaluate(({ rates, amounts, total }) => {
        const { formatMoney } = window.KhitmeeCounterCore;
        return { rates: rates.map(formatMoney), amounts: amounts.map(formatMoney), total: formatMoney(total) };
      }, { rates: expected.map(({ rate }) => rate), amounts, total });
      await expect(rows.locator(".line-rate")).toHaveText(shown.rates);
      await expect(rows.locator(".line-amount")).toHaveText(shown.amounts);
      await expect(page.locator("#subtotal")).toHaveText(shown.total);
      const posting = page.waitForRequest((request) => request.url().endsWith(".submit_sale"));
      await page.keyboard.press("F9");
      expect((await posting).postDataJSON().items).toEqual(expected);
    });
  }

  test("transfer item search uses explicit no-rate mode and adds a row without a price list", async ({ page }) => {
    await openAuthenticatedCounter(page, "/khitmee_transfer");
    const sourceValue = await page.locator("#warehouse").inputValue();
    const targetValues = await page.locator("#target-warehouse option").evaluateAll((options) =>
      options.map((node) => node.value).filter(Boolean),
    );
    const targetValue = targetValues.find((value) => value !== sourceValue);
    expect(targetValue, "seed data must provide a distinct target warehouse").toBeTruthy();
    await page.selectOption("#target-warehouse", targetValue);

    const apiRequests = [];
    page.on("request", (request) => {
      if (request.url().includes("/api/method/khitmee_ops.api.search.search_items")) apiRequests.push(request.url());
    });
    await page.locator("#item-search").fill("KM-000");
    await expect(page.locator("#search-results li").first()).toBeVisible();
    await expect(page.locator("#search-results li .rate").first()).toHaveText("—");
    await page.keyboard.press("Escape");
    await page.locator("#item-search").fill("");
    apiRequests.length = 0;

    await measureBarcodeScan(page, itemCode(0), 0);

    await expect(page.locator("#lines-body tr")).toHaveCount(1);
    expect(apiRequests).toHaveLength(1);
    expect(apiRequests[0]).toContain("include_rates=0");
    expect(apiRequests[0]).not.toContain("price_list=");
    await expect(page.locator('#lines-body tr[data-index="0"] strong')).toHaveText(itemCode(0));
  });

  test("enter during an in-flight autocomplete search reuses the same request", async ({ page }) => {
    await openAuthenticatedCounter(page);
    const cdp = await page.context().newCDPSession(page);
    await cdp.send("Network.enable");
    await cdp.send("Network.emulateNetworkConditions", {
      offline: false,
      latency: 400,
      downloadThroughput: 50 * 1024,
      uploadThroughput: 50 * 1024,
    });
    const barcode = ean13ForIndex(2);
    const apiRequests = [];
    page.on("request", (request) => {
      if (request.url().includes("/api/method/khitmee_ops.api.search.search_items") && request.url().includes(barcode)) {
        apiRequests.push(request.url());
      }
    });

    const firstRequest = page.waitForRequest((request) =>
      request.url().includes("/api/method/khitmee_ops.api.search.search_items") && request.url().includes(barcode),
      { timeout: 7000 },
    );
    await page.locator("#item-search").pressSequentially(barcode, { delay: 3 });
    await firstRequest;
    await page.keyboard.press("Enter");

    await expect(page.locator("#lines-body tr")).toHaveCount(1, { timeout: 7000 });
    expect(apiRequests, "Enter must join the in-flight search instead of duplicating it").toHaveLength(1);
  });


  test("visible suggestions refresh after the freshness window and preserve the selected item", async ({ page }) => {
    await openAuthenticatedCounter(page);
    let rate = 10;
    const requests = [];
    const item = (code) => ({
      item_code: code,
      item_name: code + " name",
      stock_uom: "Nos",
      rate,
      actual_qty: 8,
    });
    await page.route("**/api/method/khitmee_ops.api.search.search_items*", async (route) => {
      requests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ message: { items: [item("TEST-A"), item("TEST-B")] } }),
      });
    });

    await page.locator("#item-search").fill("A");
    await expect(page.locator("#search-results li").nth(1)).toBeVisible();
    await page.keyboard.press("ArrowDown");
    await expect(page.locator("#item-search")).toHaveAttribute("aria-activedescendant", "search-option-1");

    rate = 20;
    await page.evaluate(() => {
      const realNow = Date.now.bind(Date);
      Date.now = () => realNow() + 30001;
    });
    await page.keyboard.press("Enter");

    await expect(page.locator('#lines-body tr[data-index="0"] strong')).toHaveText("TEST-B");
    await expect(page.locator('#lines-body tr[data-index="0"] .line-rate')).toHaveText("20.00");
    expect(requests, "expired visible suggestions must be refreshed before Enter uses them").toHaveLength(2);
  });

  test("refresh omits the highlighted item without silently substituting another match", async ({ page }) => {
    await openAuthenticatedCounter(page);
    let includeSelected = true;
    const requests = [];
    const item = (code) => ({ item_code: code, item_name: code + " name", stock_uom: "Nos", rate: 10, actual_qty: 8 });
    await page.route("**/api/method/khitmee_ops.api.search.search_items*", async (route) => {
      requests.push(route.request().url());
      const items = includeSelected ? [item("TEST-A"), item("TEST-B")] : [item("TEST-A")];
      await route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ message: { items } }) });
    });

    await page.locator("#item-search").fill("A");
    await expect(page.locator("#search-results li").nth(1)).toBeVisible();
    await page.keyboard.press("ArrowDown");
    includeSelected = false;
    await page.evaluate(() => {
      const realNow = Date.now.bind(Date);
      Date.now = () => realNow() + 30001;
    });
    await page.keyboard.press("Enter");

    await expect.poll(() => requests.length, { message: "expired visible suggestions must be refreshed" }).toBe(2);
    await page.waitForTimeout(100);
    await expect(page.locator("#lines-body tr"), "a missing selected item must not be replaced by the first remaining match").toHaveCount(0);
    await expect(page.locator("#status")).toContainText(/no longer available/i);
  });

  for (const [action, outcome] of [
    ["Enter", "failed"],
    ["click", "failed"],
    ["click", "missing"],
    ["click", "reordered"],
  ]) {
    test(`expired suggestion selected by ${action} handles a ${outcome} refresh`, async ({ page }) => {
      await openAuthenticatedCounter(page);
      let requests = 0;
      const item = (code, rate) => ({ item_code: code, item_name: code + " name", stock_uom: "Nos", rate, actual_qty: 8 });
      await page.route("**/api/method/khitmee_ops.api.search.search_items*", async (route) => {
        requests += 1;
        if (requests > 1 && outcome === "failed") {
          await route.fulfill({ status: 503, json: { message: "Item search failed." } });
          return;
        }
        const items = requests === 1 ? [item("TEST-A", 10), item("TEST-B", 10)] : [item("TEST-A", 20)];
        if (requests > 1 && outcome === "reordered") items.unshift(item("TEST-B", 20));
        await route.fulfill({ json: { message: { items } } });
      });

      const search = page.locator("#item-search");
      const suggestion = page.locator("#search-results li button").filter({ hasText: "TEST-B" });
      await search.fill("A");
      await expect(suggestion).toBeVisible();
      await page.evaluate(() => {
        const realNow = Date.now.bind(Date);
        Date.now = () => realNow() + 30001;
      });
      if (action === "Enter") {
        await search.press("ArrowDown");
        await search.press("Enter");
      } else {
        await suggestion.click();
      }

      const lines = page.locator("#lines-body tr");
      if (outcome === "reordered") {
        await expect(lines.locator("strong")).toHaveText("TEST-B");
        await expect(lines.locator(".line-rate")).toHaveText("20.00");
      } else {
        const reason = outcome === "failed" ? "Item search failed." : /TEST-B is no longer available/;
        await expect(page.locator("#status")).toHaveText(reason);
        await expect(lines).toHaveCount(0);
      }
      expect(requests).toBe(2);
    });
  }

  for (const releaseOrder of ["oldest-first", "newest-first"]) {
    test("A-B-A pending search interleaving does not reuse an obsolete generation (" + releaseOrder + ")", async ({ page }) => {
      await openAuthenticatedCounter(page);
      const pending = [];
      await page.route("**/api/method/khitmee_ops.api.search.search_items*", (route) => {
        pending.push({ route, q: new URL(route.request().url()).searchParams.get("q") });
      });
      const fulfill = async (entry) => {
        await entry.route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            message: {
              items: [{ item_code: "TEST-" + entry.q, item_name: entry.q + " name", stock_uom: "Nos", rate: 10, actual_qty: 8 }],
            },
          }),
        });
      };

      await page.locator("#item-search").fill("A");
      await expect.poll(() => pending.filter((entry) => entry.q === "A").length).toBe(1);
      await page.locator("#item-search").fill("B");
      await expect.poll(() => pending.filter((entry) => entry.q === "B").length).toBe(1);
      await page.locator("#item-search").fill("A");
      await page.keyboard.press("Enter");
      await expect.poll(() => pending.filter((entry) => entry.q === "A").length, {
        message: "returning to A after B invalidated its generation must start a fresh lookup",
      }).toBe(2);

      const aRequests = pending.filter((entry) => entry.q === "A");
      const bRequests = pending.filter((entry) => entry.q === "B");
      const newestFirst = [aRequests[1], bRequests[0], aRequests[0]];
      const oldestFirst = [aRequests[0], bRequests[0], aRequests[1]];
      for (const entry of releaseOrder === "newest-first" ? newestFirst : oldestFirst) await fulfill(entry);

      await expect(page.locator("#lines-body tr")).toHaveCount(1);
      await expect(page.locator('#lines-body tr[data-index="0"] strong')).toHaveText("TEST-A");
    });
  }

  test("failed scan searches never add stale autocomplete items", async ({ page }) => {
    await openAuthenticatedCounter(page);
    await page.locator("#item-search").fill(itemCode(0));
    await expect(page.locator("#search-results li").first()).toBeVisible();
    await page.route("**/api/method/khitmee_ops.api.search.search_items*", (route) => route.abort());

    await page.locator("#item-search").fill(itemCode(1));
    await page.keyboard.press("Enter");
    await expect(page.locator("#status")).toContainText(/error|failed|fetch/i);
    await page.waitForTimeout(200);

    await expect(page.locator("#lines-body tr")).toHaveCount(0);
  });

  test.describe("overlapping barcode confirmations", () => {
    async function holdSearches(page) {
      const pending = [];
      await page.route("**/api/method/khitmee_ops.api.search.search_items?*", (route) => {
        pending.push(route);
      });
      return pending;
    }

    async function releaseSearch(route) {
      const isPen = new URL(route.request().url()).searchParams.get("q") === "111";
      const code = isPen ? "PEN" : "PAD";
      await route.fulfill({ json: { message: { items: [{
        item_code: code, item_name: code, stock_uom: "Nos", rate: 10, actual_qty: 8,
      }] } } });
    }

    for (const newestFirst of [false, true]) {
      for (const confirmSecond of [false, true]) {
        const order = newestFirst ? "newest first" : "oldest first";
        const second = confirmSecond ? "confirmed second scan" : "unconfirmed second term";
        test(`${second}, responses released ${order}`, async ({ page }) => {
          await openAuthenticatedCounter(page);
          const pending = await holdSearches(page);
          const input = page.locator("#item-search");
          const rows = page.locator("#lines-body tr strong");
          await input.fill("333");
          await input.press("Enter");
          await expect.poll(() => pending.length).toBe(1);
          await input.fill("111");
          if (confirmSecond) await input.press("Enter");
          await expect.poll(() => pending.length).toBe(2);

          await releaseSearch(pending[newestFirst ? 1 : 0]);
          if (newestFirst && !confirmSecond) {
            await expect(page.locator("#search-results li strong")).toHaveText("PEN");
          } else {
            await expect(rows).toHaveText(newestFirst ? "PEN" : "PAD");
          }
          await releaseSearch(pending[newestFirst ? 0 : 1]);

          if (confirmSecond) {
            await expect(rows).toHaveText(newestFirst ? ["PEN", "PAD"] : ["PAD", "PEN"]);
            await expect(page.locator("#total-qty")).toHaveText("2");
          } else {
            await expect(rows).toHaveText("PAD");
            await expect(input).toHaveValue("111");
            await expect(page.locator("#search-results li strong")).toHaveText("PEN");
          }
        });
      }
    }

    test("two repeat scans share one pending lookup and each adds a unit", async ({ page }) => {
      await openAuthenticatedCounter(page);
      const pending = await holdSearches(page);
      const input = page.locator("#item-search");
      await input.fill("111");
      await input.press("Enter");
      await expect.poll(() => pending.length).toBe(1);
      await input.press("F2");
      await input.pressSequentially("111");
      await input.press("Enter");
      await releaseSearch(pending[0]);

      await expect(page.locator("#lines-body tr strong")).toHaveText("PEN");
      await expect(page.locator('#lines-body input[data-action="qty"]')).toHaveValue("2");
      expect(pending).toHaveLength(1);
    });

    test("holding Enter during a pending lookup adds one unit", async ({ page }) => {
      await openAuthenticatedCounter(page);
      const pending = await holdSearches(page);
      await page.locator("#item-search").fill("111");
      await page.keyboard.down("Enter");
      await expect.poll(() => pending.length).toBe(1);
      await page.keyboard.down("Enter");
      await page.keyboard.down("Enter");
      await page.keyboard.up("Enter");
      await releaseSearch(pending[0]);

      await expect(page.locator("#lines-body tr strong")).toHaveText("PEN");
      await expect(page.locator('#lines-body input[data-action="qty"]')).toHaveValue("1");
    });

    test("a scan pending when the basket is cleared does not join the next basket", async ({ page }) => {
      await openAuthenticatedCounter(page);
      const pending = await holdSearches(page);
      const input = page.locator("#item-search");
      await input.fill("333");
      await input.press("Enter");
      await expect.poll(() => pending.length).toBe(1);
      await input.fill("111");
      await input.press("Enter");
      await expect.poll(() => pending.length).toBe(2);
      await releaseSearch(pending[1]);
      await expect(page.locator("#lines-body tr strong")).toHaveText("PEN");
      await page.locator("#clear-lines").click();
      await expect(page.locator("#lines-body tr")).toHaveCount(0);
      await releaseSearch(pending[0]);
      await page.waitForTimeout(200);

      await expect(page.locator("#lines-body tr")).toHaveCount(0);
    });

    test("a scan confirmed for a previous warehouse does not carry over", async ({ page }) => {
      await openAuthenticatedCounter(page);
      const pending = await holdSearches(page);
      const input = page.locator("#item-search");
      const warehouse = page.locator("#warehouse");
      const original = await warehouse.inputValue();
      const other = await warehouse.locator("option").evaluateAll((options, current) =>
        options.find((option) => option.value && option.value !== current)?.value, original);
      expect(other, "seed data must provide a distinct warehouse").toBeTruthy();
      await input.fill("333");
      await input.press("Enter");
      await expect.poll(() => pending.length).toBe(1);
      await warehouse.selectOption(other);
      await releaseSearch(pending[0]);

      await expect(page.locator("#status")).toContainText("Search context changed");
      await expect(page.locator("#lines-body tr")).toHaveCount(0);
      await expect(input).toHaveValue("333");
    });
  });

  test("quantity changes update one row without rebuilding unaffected invoice rows", async ({ page }) => {
    await openAuthenticatedCounter(page);
    await measureBarcodeScan(page, itemCode(0), 0);
    await measureBarcodeScan(page, itemCode(1), 1);

    const rowIdentity = await page.evaluate(() => {
      window.__counterRowsBefore = [...document.querySelectorAll("#lines-body tr")];
      return window.__counterRowsBefore.length;
    });
    expect(rowIdentity).toBe(2);

    await page.locator('#lines-body tr[data-index="0"] button[data-action="inc"]').click();
    await expect(page.locator('#lines-body tr[data-index="0"] input[data-action="qty"]')).toHaveValue("2");

    const preservedRows = await page.evaluate(() =>
      [...document.querySelectorAll("#lines-body tr")].filter((row, index) => row === window.__counterRowsBefore[index]).length,
    );
    expect(preservedRows, "incrementing quantity must not discard and recreate every row DOM node").toBe(2);
    await expect(page.locator("#total-qty")).toHaveText("3");
  });

  for (const [mode, endpoint] of [["sales", "submit_sale"], ["transfer", "submit_transfer"]]) {
    test(`F9 validates and submits the focused ${mode} quantity`, async ({ page }) => {
      test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
      const postings = [];
      await page.route(`**/api/method/khitmee_ops.api.vouchers.${endpoint}`, async (route) => {
        postings.push(route.request().postDataJSON());
        await route.fulfill({
          status: 422,
          json: { exc_type: "ValidationError", message: { error: { message: "Captured by test" } } },
        });
      });
      await openAuthenticatedCounter(page, `/khitmee_${mode}`);
      if (mode === "transfer") await page.selectOption("#target-warehouse", { label: "Shop 2" });
      await measureBarcodeScan(page, ean13ForIndex(0), 0);
      await measureBarcodeScan(page, ean13ForIndex(1), 1);

      const status = page.locator("#status");
      const quantity = page.getByRole("textbox", { name: "Quantity" }).last();
      await quantity.fill("3");
      await expect(quantity).toBeFocused();
      await page.keyboard.press("F9");
      await expect(status).toHaveText("Captured by test");
      expect(postings).toHaveLength(1);
      expect(postings[0].items.map(({ item_code, qty }) => [item_code, qty])).toEqual([
        [itemCode(0), 1],
        [itemCode(1), 3],
      ]);

      for (const invalid of ["invalid", ""]) {
        await quantity.fill(invalid);
        await page.keyboard.press("F9");
        await expect(status).toHaveText("Enter a quantity greater than zero.");
        await expect(quantity).toBeFocused();
        await expect(quantity).toHaveValue(invalid);
        expect(postings).toHaveLength(1);
      }
    });
  }
  test("synchronous submission freezes basket edits until posting and printing finish", async ({ page }) => {
    test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
    const submissions = [];
    await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", (route) => {
      submissions.push(route);
    });
    await openAuthenticatedCounter(page);
    await measureBarcodeScan(page, ean13ForIndex(0), 0);
    await page.evaluate(() => {
      window.KhitmeePrintBridge.printReceipt = () => new Promise((resolve) => {
        window.finishCounterPrint = () => resolve({ transport: "companion" });
      });
    });

    const rows = page.locator("#lines-body tr");
    const qty = rows.getByRole("textbox", { name: "Quantity" });
    const increment = rows.getByRole("button", { name: "Increase quantity" });
    const remove = rows.getByRole("button", { name: "Remove line" });
    const clear = page.locator("#clear-lines");
    const search = page.locator("#item-search");
    const status = page.locator("#status");
    const expectFrozenBasket = async () => {
      for (const control of [increment, remove, clear, qty, search]) {
        await expect(control).toBeDisabled();
      }
      for (const button of [increment, remove, clear]) {
        await button.evaluate((element) => element.click());
      }
      await page.keyboard.press("F2");
      await page.keyboard.type(ean13ForIndex(1));
      await page.keyboard.press("Enter");
      await expect(search).toHaveValue("");
      await expect(rows).toHaveCount(1);
      await expect(qty).toHaveValue("1");
    };

    await page.locator("#submit-print").click();
    await expect.poll(() => submissions.length).toBe(1);
    const firstPayload = submissions[0].request().postDataJSON();
    expect(firstPayload.items).toMatchObject([{ item_code: itemCode(0), qty: 1 }]);
    await expectFrozenBasket();
    await submissions[0].fulfill({
      status: 422,
      json: { message: { error: { message: "Sale rejected by fixture" } } },
    });
    await expect(status).toHaveText("Sale rejected by fixture");
    for (const control of [increment, remove, clear, qty, search]) {
      await expect(control).toBeEnabled();
    }
    await increment.click();
    await expect(qty).toHaveValue("2");
    await rows.getByRole("button", { name: "Decrease quantity" }).click();

    await page.locator("#submit-print").click();
    await expect.poll(() => submissions.length).toBe(2);
    expect(submissions[1].request().postDataJSON()).toEqual(firstPayload);
    await submissions[1].fulfill({
      json: { message: { voucher_no: "SINV-FIXTURE", receipt_payload: {} } },
    });
    await expect(status).toHaveText("Submitted SINV-FIXTURE. Printing…");
    await expectFrozenBasket();
    await page.evaluate(() => window.finishCounterPrint());
    await expect(status).toHaveText("Submitted SINV-FIXTURE and sent to printer.");
    await expect(rows).toHaveCount(0);
    await expect(search).toBeFocused();
    await measureBarcodeScan(page, ean13ForIndex(1), 0);
  });

  test("synchronous submission returns scanner focus after browser print fallback closes", async ({ page }) => {
    test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
    await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", (route) => route.fulfill({
      json: { message: { voucher_no: "SINV-FIXTURE", receipt_payload: {} } },
    }));
    await page.route("**/fixture/print-disabled", (route) => route.fulfill({ status: 503 }));
    await page.addInitScript(() => { window.print = () => {}; });
    await openAuthenticatedCounter(page);
    await measureBarcodeScan(page, ean13ForIndex(0), 0);

    const search = page.locator("#item-search");
    await expect(search).toBeFocused();
    await page.keyboard.press("F9");
    const dialog = page.locator("#print-fallback-dialog");
    await expect(dialog).toBeVisible();
    await dialog.getByRole("button", { name: "Close" }).click();
    await expect(dialog).toBeHidden();
    await expect(search).toBeFocused();
    await page.keyboard.type(ean13ForIndex(1));
    await page.keyboard.press("Enter");
    await expect(page.locator("#lines-body tr strong")).toHaveText(itemCode(1));
  });

  test("packing prices update after quantity edits, steppers, and repeat scans", async ({ page }) => {
    test.skip(!fixtureMode, "The pricing replay requires the read-only browser fixture");
    await openAuthenticatedCounter(page);
    const priceRequests = [];
    await page.route("**/api/method/khitmee_ops.api.search.search_items?*", async (route) => {
      priceRequests.push(new URL(route.request().url()).searchParams.get("include_packing_rates"));
      await route.fulfill({ json: { message: { items: [{
        item_code: "BAG", item_name: "Bag", stock_uom: "Piece", barcode: "666", actual_qty: 100, rate: 900,
        packing_rates: [{ packing_unit: 10, rate: 750 }, { packing_unit: 0, rate: 900 }],
      }] } } });
    });
    const scan = () => page.locator("#item-search").evaluate((input) => {
      input.value = "666";
      input.dispatchEvent(new Event("input", { bubbles: true }));
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    });

    const row = page.locator("#lines-body tr").first();
    const qty = row.locator('[data-action="qty"]');
    const rate = row.locator(".line-rate");
    const amount = row.locator(".line-amount");
    await scan();
    await expect(rate).toHaveText("900.00");

    await qty.fill("10");
    await qty.blur();
    await expect(rate).toHaveText("750.00");
    await expect(amount).toHaveText("7,500.00");
    await qty.fill("9");
    await qty.blur();
    await expect(rate).toHaveText("900.00");
    await row.locator('[data-action="inc"]').click();
    await expect(rate).toHaveText("750.00");
    await row.locator('[data-action="dec"]').click();
    await expect(rate).toHaveText("900.00");
    await scan();
    await expect(qty).toHaveValue("10");
    await expect(rate).toHaveText("750.00");
    expect(priceRequests).toEqual(["1"]);
  });

  test("large invoice edits preserve displayed amounts and the ordered posting payload", async ({ page }) => {
    test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
    await page.route("**/api/method/khitmee_ops.api.search.get_counter_context?*", async (route) => {
      const response = await route.fetch();
      const body = await response.json();
      body.message.background_sales_enabled = true;
      await route.fulfill({ response, json: body });
    });
    await page.route("**/api/method/khitmee_ops.api.search.search_items?*", async (route) => {
      const code = new URL(route.request().url()).searchParams.get("q");
      const index = Number(code.slice(3)) - 1;
      await route.fulfill({ json: { message: { items: [{
        item_code: code,
        item_name: code + " name",
        stock_uom: "Nos",
        actual_qty: 100,
        rate: (240 + index) / 100,
      }] } } });
    });
    let payload;
    await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", async (route) => {
      payload = route.request().postDataJSON();
      await route.fulfill({
        status: 422,
        json: { exc_type: "ValidationError", message: { error: { message: "Captured by test" } } },
      });
    });
    await openAuthenticatedCounter(page);

    // The replay checks browser behavior. Use real trusted events in the timing workloads.
    const codes = Array.from({ length: 102 }, (_, index) => itemCode(index));
    await page.evaluate(async (itemCodes) => {
      const input = document.getElementById("item-search");
      const lines = document.getElementById("lines-body");
      for (const code of itemCodes) {
        await new Promise((resolve) => {
          const observer = new MutationObserver(() => {
            observer.disconnect();
            resolve();
          });
          observer.observe(lines, { childList: true });
          input.value = code;
          input.dispatchEvent(new Event("input", { bubbles: true }));
          input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
        });
      }
    }, codes);
    const rows = page.locator("#lines-body tr");
    await expect(rows).toHaveCount(102);
    await rows.nth(0).locator("input").fill("1.25");
    await rows.nth(0).locator("input").press("Tab");
    await rows.nth(1).locator('button[data-action="remove"]').click();
    await rows.nth(1).locator('button[data-action="inc"]').click();

    const expected = codes.flatMap((code, index) => {
      if (index === 1) return [];
      const rateCents = 240 + index;
      const qty = index === 0 ? 1.25 : index === 2 ? 2 : 1;
      return [{ code, qty, rateCents, amountCents: qty * rateCents }];
    });
    const decimal = (cents) => (cents / 100).toFixed(2);
    const totalCents = expected.reduce((sum, item) => sum + item.amountCents, 0);
    await expect(rows.locator("strong")).toHaveText(expected.map((item) => item.code));
    await expect(rows.nth(0).locator(".line-amount")).toHaveText("3.00");
    await expect(rows.nth(1).locator(".line-amount")).toHaveText("4.84");
    await expect(page.locator("#total-qty")).toHaveText("102.25");
    await expect(page.locator("#subtotal")).toHaveText(decimal(totalCents));
    await page.keyboard.press("F9");
    await expect(page.locator("#status")).toContainText("Captured by test");
    expect(payload.items).toEqual(expected.map((item) => ({
      item_code: item.code, qty: item.qty, rate: item.rateCents / 100, uom: "Nos",
    })));
    expect(payload.displayed_terms).toEqual({
      rates: expected.map((item) => decimal(item.rateCents)),
      amounts: expected.map((item) => decimal(item.amountCents)),
      total: decimal(totalCents),
    });
    const evidencePath = process.env.WEB_INVOICE_EVIDENCE;
    if (evidencePath) {
      const invoice = {
        rowOrder: await rows.locator("strong").allTextContents(),
        totalQty: await page.locator("#total-qty").textContent(),
        subtotal: await page.locator("#subtotal").textContent(),
        items: payload.items,
        displayedTerms: payload.displayed_terms,
      };
      fs.writeFileSync(evidencePath, `${JSON.stringify({ schemaVersion: 1, invoice }, null, 2)}\n`, { flag: "wx" });
    }
  });


  for (const scenario of [
    {
      name: "sums ERPNext-rounded rows before the payable total",
      count: 100, rate: 1.24, qty: 0.1, precision: 2, roundedTotalEnabled: false,
      expectedRate: "1.24", expectedAmount: "0.12", expectedTotal: "12.00",
    },
    {
      name: "quotes ERPNext rounded payable totals",
      count: 101, rate: 333, qty: 0.5, precision: 2, roundedTotalEnabled: true,
      expectedRate: "333.00", expectedAmount: "166.50", expectedTotal: "16816.00",
    },
    {
      name: "preserves three-decimal currency precision",
      count: 100, rate: 1.234, qty: 1, precision: 3, roundedTotalEnabled: false,
      expectedRate: "1.234", expectedAmount: "1.234", expectedTotal: "123.400",
    },
  ]) {
    test(`background sale terms ${scenario.name}`, async ({ page }) => {
      test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
      await page.route("**/api/method/khitmee_ops.api.search.get_counter_context?*", async (route) => {
        const response = await route.fetch();
        const body = await response.json();
        body.message.background_sales_enabled = true;
        body.message.sale_terms = {
          rounding_method: "Banker's Rounding (legacy)",
          rounded_total_enabled: scenario.roundedTotalEnabled,
          default_currency: "MMK",
          company_currencies: { "Counter Fixture": "MMK" },
          currencies: {
            MMK: {
              rate_precision: scenario.precision,
              amount_precision: scenario.precision,
              total_precision: scenario.precision,
              rounded_total_precision: scenario.precision,
              smallest_currency_fraction_value: null,
            },
          },
        };
        await route.fulfill({ response, json: body });
      });
      await page.route("**/api/method/khitmee_ops.api.search.search_items?*", async (route) => {
        const code = new URL(route.request().url()).searchParams.get("q");
        await route.fulfill({ json: { message: { items: [{
          item_code: code,
          item_name: code + " name",
          stock_uom: "Kg",
          actual_qty: 100,
          rate: scenario.rate,
        }] } } });
      });
      let payload;
      await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", async (route) => {
        payload = route.request().postDataJSON();
        await route.fulfill({
          status: 422,
          json: { exc_type: "ValidationError", message: { error: { message: "Captured by test" } } },
        });
      });
      await openAuthenticatedCounter(page);

      const codes = Array.from({ length: scenario.count }, (_, index) => itemCode(index));
      await page.evaluate(async (itemCodes) => {
        const input = document.getElementById("item-search");
        const lines = document.getElementById("lines-body");
        for (const code of itemCodes) {
          await new Promise((resolve) => {
            const observer = new MutationObserver(() => {
              observer.disconnect();
              resolve();
            });
            observer.observe(lines, { childList: true });
            input.value = code;
            input.dispatchEvent(new Event("input", { bubbles: true }));
            input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
          });
        }
      }, codes);
      const rows = page.locator("#lines-body tr");
      await expect(rows).toHaveCount(scenario.count);
      await page.evaluate((qty) => {
        for (const input of document.querySelectorAll('#lines-body input[data-action="qty"]')) {
          input.value = String(qty);
          input.dispatchEvent(new Event("change", { bubbles: true }));
        }
      }, scenario.qty);

      await page.keyboard.press("F9");
      await expect(page.locator("#status")).toContainText("Captured by test");
      expect(payload.items).toHaveLength(scenario.count);
      expect(payload.displayed_terms.rates).toHaveLength(scenario.count);
      expect(payload.displayed_terms.amounts).toHaveLength(scenario.count);
      expect(new Set(payload.displayed_terms.rates)).toEqual(new Set([scenario.expectedRate]));
      expect(new Set(payload.displayed_terms.amounts)).toEqual(new Set([scenario.expectedAmount]));
      expect(payload.displayed_terms.total).toBe(scenario.expectedTotal);
    });
  }

  for (const scenario of [
    { method: "Commercial Rounding", expected: "1.01" },
    { method: "Banker's Rounding", expected: "1.00" },
  ]) {
    test(`sales display uses ERPNext ${scenario.method} tie behavior`, async ({ page }) => {
      test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
      await page.route("**/api/method/khitmee_ops.api.search.get_counter_context?*", async (route) => {
        const response = await route.fetch();
        const body = await response.json();
        body.message.sale_terms.rounding_method = scenario.method;
        await route.fulfill({ response, json: body });
      });
      await page.route("**/api/method/khitmee_ops.api.search.search_items?*", async (route) => {
        const code = new URL(route.request().url()).searchParams.get("q");
        await route.fulfill({ json: { message: { items: [{
          item_code: code, item_name: code + " name", stock_uom: "Nos", rate: 1.005, actual_qty: 100,
        }] } } });
      });
      await openAuthenticatedCounter(page);
      await measureBarcodeScan(page, "TIE", 0);
      await expect(page.locator('#lines-body tr[data-index="0"] .line-rate')).toHaveText(scenario.expected);
      await expect(page.locator('#lines-body tr[data-index="0"] .line-amount')).toHaveText(scenario.expected);
      await expect(page.locator("#subtotal")).toHaveText(scenario.expected);
    });
  }

  test("deleting an early line preserves the amounts and controls of the remaining rows", async ({ page }) => {
    await openAuthenticatedCounter(page);
    const rates = { "TEST-A": 12.34, "TEST-B": 0.105, "TEST-C": 1.005 };
    await page.route("**/api/method/khitmee_ops.api.search.search_items*", async (route) => {
      const code = new URL(route.request().url()).searchParams.get("q");
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ message: { items: [{ item_code: code, stock_uom: "Nos", rate: rates[code] }] } }),
      });
    });
    for (const [index, code] of Object.keys(rates).entries()) await measureBarcodeScan(page, code, index);

    const rows = page.locator("#lines-body tr");
    await rows.nth(2).locator("input").fill("2.125");
    await rows.nth(2).locator("input").blur();
    await rows.nth(1).locator("input").evaluate((input) => { input.value = "99"; });
    await rows.nth(2).evaluate((row) => { window.__remainingRow = row; });
    await rows.first().locator('[data-action="remove"]').click();

    await expect(rows).toHaveCount(2);
    await expect(rows.nth(0)).toHaveAttribute("data-index", "0");
    await expect(rows.nth(0).locator("input")).toHaveValue("1");
    await expect(rows.nth(1)).toHaveAttribute("data-index", "1");
    expect(await rows.nth(1).evaluate((row) => row === window.__remainingRow)).toBe(true);
    await expect(rows.nth(1).locator("strong")).toHaveText("TEST-C");
    await expect(rows.nth(1).locator("input")).toHaveValue("2.125");
    const preservedAmount = await page.evaluate((value) => window.KhitmeeCounterCore.formatMoney(value), 2.125 * 1.01);
    await expect(rows.nth(1).locator(".line-amount")).toHaveText(preservedAmount);

    await rows.nth(1).locator('[data-action="inc"]').click();
    await expect(rows.nth(1).locator("input")).toHaveValue("3.125");
    const expectedSubtotal = await page.evaluate((value) => window.KhitmeeCounterCore.formatMoney(value), 0.11 + 3.16);
    await expect(page.locator("#subtotal")).toHaveText(expectedSubtotal);
  });

  test("scanning ten distinct lines has a linear DOM-mutation budget", async ({ page }) => {
    await openAuthenticatedCounter(page);
    await resetProbe(page);
    let rows = 0;
    for (let index = 0; index < 10; index += 1) {
      await measureBarcodeScan(page, itemCode(index), rows);
      rows += 1;
    }
    const probe = await probeSummary(page);
    expect(probe.addedNodes, "ten scanned rows should append rows incrementally rather than rebuild the table").toBeLessThanOrEqual(70);
    expect(probe.mutationRecords, "ten scanned rows should stay within the incremental rendering mutation budget").toBeLessThanOrEqual(70);
  });

  test("autocomplete keyboard navigation preserves option DOM nodes", async ({ page }) => {
    await openAuthenticatedCounter(page);
    await page.locator("#item-search").fill("KM-000");
    await expect(page.locator("#search-results li").nth(1)).toBeVisible();
    await page.evaluate(() => {
      window.__searchOptionsBefore = [...document.querySelectorAll("#search-results li")];
    });
    await page.keyboard.press("ArrowDown");
    await expect(page.locator("#item-search")).toHaveAttribute("aria-activedescendant", "search-option-1");
    const preservedOptions = await page.evaluate(() =>
      [...document.querySelectorAll("#search-results li")].filter((row, index) => row === window.__searchOptionsBefore[index]).length,
    );
    expect(preservedOptions, "arrow-key navigation should update selection state without rebuilding the autocomplete list").toBeGreaterThanOrEqual(2);
  });

  test("repeated scan-and-clear cycles do not retain invoice row memory", async ({ page }) => {
    await openAuthenticatedCounter(page);
    const cdp = await page.context().newCDPSession(page);
    const collect = async () => {
      await cdp.send("HeapProfiler.enable");
      await cdp.send("HeapProfiler.collectGarbage");
      await page.evaluate(() => window.gc && window.gc());
      await page.waitForTimeout(100);
      const metrics = await cdp.send("Performance.getMetrics");
      return metrics.metrics.find((metric) => metric.name === "JSHeapUsedSize")?.value || 0;
    };
    await cdp.send("Performance.enable");
    const before = await collect();

    for (let cycle = 0; cycle < 3; cycle += 1) {
      let rows = 0;
      for (let index = 0; index < 5; index += 1) {
        await measureBarcodeScan(page, itemCode(cycle * 5 + index), rows);
        rows += 1;
      }
      await page.locator("#clear-lines").click();
      await expect(page.locator("#lines-body tr")).toHaveCount(0);
    }

    const after = await collect();
    expect(after - before, "heap growth after GC across repeated scan/clear cycles").toBeLessThan(4 * 1024 * 1024);
  });

  test("changing sales customers requires clearing the priced basket", async ({ page }) => {
    test.skip(!fixtureMode, "Uses synthetic customer prices");
    await openAuthenticatedCounter(page);
    const ann = "KM-CUST-0001";
    const bob = "KM-CUST-0002";
    const rates = { [ann]: 500, [bob]: 400 };
    await page.route("**/api/method/khitmee_ops.api.search.search_items?*", (route) => {
      const customer = new URL(route.request().url()).searchParams.get("customer");
      return route.fulfill({
        json: { message: { items: [{ item_code: "PEN", stock_uom: "Piece", rate: rates[customer] }] } },
      });
    });

    const customer = page.locator("#customer");
    const rows = page.locator("#lines-body tr");
    const subtotal = page.locator("#subtotal");
    const resetHint = page.getByText("Clear the basket to change customers.");
    const search = page.locator("#item-search");
    await customer.selectOption("");
    await search.fill("111");
    await search.press("Enter");
    await expect(customer).toBeFocused();
    await expect(customer).toBeEnabled();
    await expect(rows).toHaveCount(0);
    await search.clear();

    for (const selected of [ann, bob, ann]) {
      await customer.selectOption(selected);
      await measureBarcodeScan(page, "111", 0);
      await expect(customer).toBeDisabled();
      await expect(customer).toHaveValue(selected);
      await expect(resetHint).toBeVisible();
      const [rate, total, empty] = await page.evaluate(
        (price) => [price, price * 2, 0].map(window.KhitmeeCounterCore.formatMoney), rates[selected],
      );
      await expect(rows.locator(".line-rate")).toHaveText(rate);
      await expect(subtotal).toHaveText(rate);

      await measureBarcodeRepeat(page, "111", 0, 2);
      await expect(rows).toHaveCount(1);
      await expect(rows.locator(".line-amount")).toHaveText(total);
      await expect(subtotal).toHaveText(total);

      await page.locator("#clear-lines").click();
      await expect(rows).toHaveCount(0);
      await expect(subtotal).toHaveText(empty);
      await expect(customer).toBeEnabled();
      await expect(resetHint).toBeHidden();
    }
  });

  test("HTTP 409 needs_review preserves recovery record, keeps basket frozen, and shows reconciliation message", async ({ page }) => {
    test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
    const reconciliationMessage = "Ask a supervisor to reconcile this request before accepting payment or releasing goods.";
    await page.route("**/api/method/khitmee_ops.api.search.get_counter_context?*", async (route) => {
      const response = await route.fetch();
      const body = await response.json();
      body.message.background_sales_enabled = true;
      await route.fulfill({ response, json: body });
    });
    await page.route("**/api/method/khitmee_ops.api.search.search_items?*", (route) => route.fulfill({
      json: { message: { items: [{ item_code: "ITEM-409", item_name: "Item 409", stock_uom: "Nos", actual_qty: 50, rate: 10 }] } },
    }));
    const submittedIds = [];
    await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", async (route) => {
      submittedIds.push(route.request().postDataJSON().client_voucher_id);
      await route.fulfill({
        status: 409,
        json: { message: { error: { code: "needs_review", message: reconciliationMessage } } },
      });
    });
    let reconciled = false;
    await page.route("**/api/method/khitmee_ops.api.vouchers.get_sale_status?*", async (route) => {
      const id = new URL(route.request().url()).searchParams.get("client_voucher_id");
      if (!reconciled) {
        return route.fulfill({ status: 404, json: { message: { error: { code: "not_found", message: "No sale was found for this request." } } } });
      }
      return route.fulfill({
        json: {
          message: {
            status: "posted",
            client_voucher_id: id,
            voucher_no: "ACC-SINV-409-RECONCILED",
            receipt: {
              voucher_no: "ACC-SINV-409-RECONCILED",
              receipt_payload: { voucher_no: "ACC-SINV-409-RECONCILED", printer_type: "voucher" },
            },
          },
        },
      });
    });
    await openAuthenticatedCounter(page);
    await measureBarcodeScan(page, "ITEM-409", 0);
    await page.keyboard.press("F9");

    await expect(page.locator("#status")).toContainText(reconciliationMessage);
    await expect(page.locator("#clear-lines")).toBeDisabled();
    await expect(page.locator("#item-search")).toBeDisabled();
    await expect(page.locator("#warehouse")).toBeDisabled();
    await expect(page.locator("#customer")).toBeDisabled();
    await expect(page.locator("#submit-print")).toBeEnabled();

    const storedAfter409 = await page.evaluate(() => sessionStorage.getItem("khitmee.counter.sale.Fixture Cashier"));
    expect(storedAfter409).toBeTruthy();
    const pendingId = JSON.parse(storedAfter409).payload.client_voucher_id;
    expect(submittedIds).toEqual([pendingId]);

    await page.reload();
    await expect(page.locator("#status")).toContainText(reconciliationMessage);
    await expect(page.locator("#clear-lines")).toBeDisabled();
    await expect.poll(() => submittedIds.length).toBe(2);
    expect(submittedIds).toEqual([pendingId, pendingId]);

    reconciled = true;
    await page.locator("#submit-print").click();
    await expect(page.locator("#status")).toContainText("Submitted ACC-SINV-409-RECONCILED");
    await expect(page.locator("#clear-lines")).toBeEnabled();
    expect(await page.evaluate(() => sessionStorage.getItem("khitmee.counter.sale.Fixture Cashier"))).toBeNull();
  });

  test("HTTP 409 idempotency_conflict unlocks basket and rotates client_voucher_id", async ({ page }) => {
    test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
    await page.route("**/api/method/khitmee_ops.api.search.search_items?*", (route) => route.fulfill({
      json: { message: { items: [{ item_code: "ITEM-CONFLICT", item_name: "Conflict Item", stock_uom: "Nos", actual_qty: 50, rate: 10 }] } },
    }));
    const submittedIds = [];
    await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", async (route) => {
      const id = route.request().postDataJSON().client_voucher_id;
      submittedIds.push(id);
      if (submittedIds.length === 1) {
        return route.fulfill({
          status: 409,
          json: { message: { error: { code: "idempotency_conflict", message: "Use a new client voucher ID for a different sale." } } },
        });
      }
      return route.fulfill({
        json: {
          message: {
            voucher_no: "ACC-SINV-409-NEW",
            receipt_payload: { voucher_no: "ACC-SINV-409-NEW", printer_type: "voucher" },
          },
        },
      });
    });
    await openAuthenticatedCounter(page);
    await measureBarcodeScan(page, "ITEM-CONFLICT", 0);
    await page.keyboard.press("F9");

    await expect(page.locator("#status")).toContainText("Use a new client voucher ID for a different sale.");
    await expect(page.locator("#clear-lines")).toBeEnabled();
    await expect(page.locator("#item-search")).toBeEnabled();

    await page.keyboard.press("F9");
    await expect(page.locator("#status")).toContainText("Submitted ACC-SINV-409-NEW");
    expect(submittedIds).toHaveLength(2);
    expect(submittedIds[1]).not.toBe(submittedIds[0]);
  });

  for (const scenario of [
    { method: "Banker's Rounding", rate: 76054837.835, expectedNumber: 76054837.84, expectedTerm: "76054837.84" },
    { method: "Banker's Rounding (legacy)", rate: 76054837.835, expectedNumber: 76054837.83, expectedTerm: "76054837.83" },
    { method: "Commercial Rounding", rate: 76054837.835, expectedNumber: 76054837.84, expectedTerm: "76054837.84" },
  ]) {
    test(`sales display and terms preserve large midpoint precision under ${scenario.method}`, async ({ page }) => {
      test.skip(!fixtureMode, "The posting replay requires the read-only browser fixture");
      await page.route("**/api/method/khitmee_ops.api.search.get_counter_context?*", async (route) => {
        const response = await route.fetch();
        const body = await response.json();
        body.message.background_sales_enabled = true;
        body.message.sale_terms.rounding_method = scenario.method;
        await route.fulfill({ response, json: body });
      });
      await page.route("**/api/method/khitmee_ops.api.search.search_items?*", async (route) => {
        const code = new URL(route.request().url()).searchParams.get("q");
        await route.fulfill({
          json: {
            message: {
              items: [{
                item_code: code, item_name: code + " name", stock_uom: "Nos", rate: scenario.rate, actual_qty: 100,
              }],
            },
          },
        });
      });
      let payload;
      await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", async (route) => {
        payload = route.request().postDataJSON();
        await route.fulfill({
          status: 422,
          json: { exc_type: "ValidationError", message: { error: { message: "Captured by test" } } },
        });
      });
      await openAuthenticatedCounter(page);
      await measureBarcodeScan(page, itemCode(0), 0);
      const expectedDisplay = await page.evaluate((value) => window.KhitmeeCounterCore.formatMoney(value), scenario.expectedNumber);
      await expect(page.locator('#lines-body tr[data-index="0"] .line-rate')).toHaveText(expectedDisplay);
      await expect(page.locator('#lines-body tr[data-index="0"] .line-amount')).toHaveText(expectedDisplay);
      await expect(page.locator("#subtotal")).toHaveText(expectedDisplay);

      const remaining = Array.from({ length: 99 }, (_, index) => itemCode(index + 1));
      await page.evaluate(async (itemCodes) => {
        const input = document.getElementById("item-search");
        const lines = document.getElementById("lines-body");
        for (const code of itemCodes) {
          await new Promise((resolve) => {
            const observer = new MutationObserver(() => {
              observer.disconnect();
              resolve();
            });
            observer.observe(lines, { childList: true });
            input.value = code;
            input.dispatchEvent(new Event("input", { bubbles: true }));
            input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
          });
        }
      }, remaining);
      await page.keyboard.press("F9");
      await expect(page.locator("#status")).toContainText("Captured by test");
      expect(payload.displayed_terms.rates[0]).toBe(scenario.expectedTerm);
      expect(payload.displayed_terms.amounts[0]).toBe(scenario.expectedTerm);
    });
  }
});
