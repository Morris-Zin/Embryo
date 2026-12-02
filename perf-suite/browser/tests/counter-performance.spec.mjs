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
      await page.keyboard.press("Enter");
      await expect.poll(() => pending.filter((entry) => entry.q === "A").length).toBe(1);
      await page.clock.install({ time: new Date(0) });
      await page.clock.pauseAt(new Date(60_000));
      await page.locator("#item-search").evaluate((input) => {
        input.value = "B";
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
      await expect.poll(() => pending[0].route.request().failure()?.errorText, {
        message: "changing the query should cancel the old lookup before the debounce elapses",
      }).toBe("net::ERR_ABORTED");
      expect(pending).toHaveLength(1);
      await page.clock.runFor(100);
      await expect.poll(() => pending.filter((entry) => entry.q === "B").length).toBe(1);
      await page.clock.resume();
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

      await expect.poll(() => [aRequests[0], bRequests[0]].map((entry) => entry.route.request().failure()?.errorText), {
        message: "both obsolete lookups should release their browser requests",
      }).toEqual(["net::ERR_ABORTED", "net::ERR_ABORTED"]);
      await expect(page.locator("#lines-body tr")).toHaveCount(1);
      await expect(page.locator('#lines-body tr[data-index="0"] strong')).toHaveText("TEST-A");
      await expect(page.locator('#lines-body tr input[data-action="qty"]')).toHaveValue("1");
      await expect(page.locator("#status")).toContainText("Ready");
    });
  }

  for (const field of ["customer", "warehouse"]) {
    test("changing the " + field + " invalidates an in-flight Enter selection", async ({ page }) => {
      await openAuthenticatedCounter(page);
      const selector = page.locator("#" + field);
      const original = await selector.inputValue();
      const current = await selector.locator("option").evaluateAll((options, selected) =>
        options.map(option => option.value).find(value => value && value !== selected), original);
      expect(current, "the seeded counter must have two selectable scopes").toBeTruthy();
      const pending = [];
      const reply = (route, rate, actualQty) => route.fulfill({
        status: 200,
        json: { message: { items: [{
          item_code: "TEST-SCOPE",
          item_name: "Scoped item",
          stock_uom: "Nos",
          rate,
          actual_qty: actualQty,
        }] } },
      });
      await page.route("**/api/method/khitmee_ops.api.search.search_items*", async (route) => {
        const scope = new URL(route.request().url()).searchParams.get(field);
        pending.push({ route, scope });
        if (scope === current) await reply(route, 11.11, 500);
      });

      await page.locator("#item-search").fill("TEST-SCOPE");
      await page.keyboard.press("Enter");
      await expect.poll(() => pending.map(entry => entry.scope)).toEqual([original]);
      await selector.selectOption(current);
      await expect(page.locator("#search-results .rate")).toHaveText("11.11");
      await expect(page.locator("#search-results .qty")).toHaveText("Stock 500");
      expect(pending.map(entry => entry.scope)).toEqual([original, current]);
      await reply(pending[0].route, 18.46, 480);
      await expect.poll(() => pending[0].route.request().failure()?.errorText).toBe("net::ERR_ABORTED");
      await expect(page.locator("#lines-body tr")).toHaveCount(0);

      await page.locator("#search-results button").click();
      await expect(page.locator("#lines-body .line-rate")).toHaveText("11.11");
      await expect(page.locator("#subtotal")).toHaveText("11.11");
    });
  }

  test("customer refill refreshes visible suggestions when it selects a customer", async ({ page }) => {
    await openAuthenticatedCounter(page);
    const customer = page.locator("#customer");
    const selected = await customer.inputValue();
    expect(selected).toBeTruthy();
    await customer.selectOption("");
    const scopes = [];
    await page.route("**/api/method/khitmee_ops.api.search.search_items*", async (route) => {
      const scope = new URL(route.request().url()).searchParams.get("customer");
      scopes.push(scope);
      await route.fulfill({
        status: 200,
        json: { message: { items: [{
          item_code: "TEST-REFILL",
          item_name: "Customer price",
          stock_uom: "Nos",
          rate: scope === selected ? 11.11 : 18.46,
          actual_qty: 480,
        }] } },
      });
    });
    await page.route("**/api/method/khitmee_ops.api.search.search_customers*", (route) => route.fulfill({
      status: 200,
      json: { message: { customers: [{ name: selected, customer_name: "Matched customer" }], has_more: false } },
    }));

    await page.locator("#item-search").fill("TEST-REFILL");
    await expect(page.locator("#search-results .rate")).toHaveText("18.46");
    await page.locator("#customer-search").fill("Matched customer");
    await expect(customer).toHaveValue(selected);
    await expect(page.locator("#search-results .rate")).toHaveText("11.11");
    expect(scopes).toEqual([null, selected]);
  });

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
    const preservedAmount = await page.evaluate((value) => window.KhitmeeCounterCore.formatMoney(value), 2.125 * 1.005);
    await expect(rows.nth(1).locator(".line-amount")).toHaveText(preservedAmount);

    await rows.nth(1).locator('[data-action="inc"]').click();
    await expect(rows.nth(1).locator("input")).toHaveValue("3.125");
    const expectedSubtotal = await page.evaluate((value) => window.KhitmeeCounterCore.formatMoney(value), 0.105 + 3.125 * 1.005);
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
});
