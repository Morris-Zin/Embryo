import { expect, test } from "@playwright/test";
import { itemCode, measureBarcodeScan } from "../lib/counter_bench.mjs";
import { startCounterFixture } from "../lib/counter_fixture.mjs";

let fixture;
test.beforeAll(async () => {
  fixture = await startCounterFixture();
});
test.afterAll(async () => {
  await fixture?.close();
});

async function openSalesCounter(page) {
  await page.goto(fixture.baseUrl + "/khitmee_sales", { waitUntil: "domcontentloaded" });
  await expect(page.locator("#status")).toContainText(/^Ready\b/);
}

test("filtering preserves the blank choice and sends only an explicitly selected credit customer", async ({ page }) => {
  const select = page.locator("#customer");
  const options = select.locator("option");
  const filter = page.locator("#customer-search");
  const payloads = [];
  await page.route("**/api/method/khitmee_ops.api.vouchers.submit_sale", async (route) => {
    payloads.push(route.request().postDataJSON());
    await route.fulfill({
      status: 422,
      json: { exc_type: "ValidationError", message: { error: { message: "Captured by test" } } },
    });
  });
  await openSalesCounter(page);
  await expect(select).toHaveValue("");
  await expect(page.locator("#payment-mode")).toHaveValue("");
  await measureBarcodeScan(page, itemCode(0), 0);

  await filter.fill("0001");
  await expect(options).toHaveText(["Choose customer", "Khit Customer 0001"]);
  await expect(select).toHaveValue("");
  await page.locator("#submit-print").click();
  await expect(select).toBeFocused();
  expect(payloads).toHaveLength(0);

  await select.selectOption("KM-CUST-0001");
  await filter.fill("0002");
  await expect(options).toHaveText(["Choose customer", "Khit Customer 0001", "Khit Customer 0002"]);
  await expect(select).toHaveValue("KM-CUST-0001");
  await page.locator("#submit-print").click();
  await expect(page.locator("#status")).toHaveText("Captured by test");
  expect(payloads).toHaveLength(1);
  expect(payloads[0]).toMatchObject({ customer: "KM-CUST-0001", payment_mode: null });
});

for (const obsoleteRequest of ["first page", "Load more"]) {
  test("an obsolete " + obsoleteRequest + " reply cannot replace current customer results or pagination", async ({ page }) => {
    const select = page.locator("#customer");
    const options = select.locator("option");
    const filter = page.locator("#customer-search");
    const more = page.locator("#customer-more");
    const requests = [];
    await page.addInitScript(() => {
      const readJson = Response.prototype.json;
      window.settledCustomerSearches = [];
      Response.prototype.json = async function () {
        const body = await readJson.call(this);
        if (this.url.includes(".search_customers?")) {
          setTimeout(() => window.settledCustomerSearches.push(this.url), 0);
        }
        return body;
      };
    });
    await page.route("**/api/method/khitmee_ops.api.search.search_customers?*", (route) => {
      requests.push(route);
    });
    async function requestAt(index, query, start) {
      await expect.poll(() => requests.length).toBe(index + 1);
      const route = requests[index];
      const params = new URL(route.request().url()).searchParams;
      expect([params.get("query"), params.get("start")]).toEqual([query, String(start)]);
      return route;
    }
    async function reply(route, name, nextStart) {
      await route.fulfill({ json: { message: {
        customers: [{ name, customer_name: name }],
        has_more: Boolean(nextStart),
        next_start: nextStart,
      } } });
      await expect.poll(() => page.evaluate(
        (url) => window.settledCustomerSearches.includes(url), route.request().url(),
      )).toBe(true);
    }

    await openSalesCounter(page);
    await select.selectOption("KM-CUST-0001");
    await filter.fill("B");
    let obsolete = await requestAt(0, "B", 0);
    let nextIndex = 1;
    if (obsoleteRequest === "Load more") {
      await reply(obsolete, "Bob", 50);
      await more.click();
      obsolete = await requestAt(nextIndex++, "B", 50);
    }
    await filter.fill("A");
    await reply(await requestAt(nextIndex++, "A", 0), "Ann", 25);
    await reply(obsolete, "Bobette", 0);
    await expect(filter).toHaveValue("A");
    await expect(select).toHaveValue("KM-CUST-0001");
    await expect(options).toHaveText(["Choose customer", "Khit Customer 0001", "Ann"]);
    await expect(more).toBeVisible();

    await more.click();
    await reply(await requestAt(nextIndex, "A", 25), "Anna", 0);
    await expect(options).toHaveText(["Choose customer", "Khit Customer 0001", "Ann", "Anna"]);
    await expect(select).toHaveValue("KM-CUST-0001");
    await expect(more).toBeHidden();
  });
}
