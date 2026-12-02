import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { realpathSync } from "node:fs";
import { writeFile } from "node:fs/promises";
import { availableParallelism, platform, release } from "node:os";
import { parseArgs } from "node:util";
import * as bench from "./lib/counter_bench.mjs";
import { startCounterFixture } from "./lib/counter_fixture.mjs";

const { values: options } = parseArgs({
  options: {
    "fixture-app-root": { type: "string" },
    live: { type: "boolean" },
    "live-core-sha256": { type: "string" },
    "dataset-id": { type: "string" },
    "slow-first": { type: "boolean" },
    samples: { type: "string", default: "12" },
    output: { type: "string" },
  },
});
const live = !!options.live;
assert(options.output && live !== !!options["fixture-app-root"],
  "Use --output FILE and exactly one of --fixture-app-root PATH or --live");
const count = Number(options.samples);
assert(/^\d+$/.test(options.samples) && Number.isSafeInteger(count) && count >= 1 && count <= 512,
  "--samples must be an integer between 1 and 512");
const appRoot = live ? null : realpathSync(options["fixture-app-root"]);
const coreSha256 = options["live-core-sha256"];
const liveUrl = process.env.BENCH_URL || bench.DEFAULT_BASE_URL;
if (live) {
  assert.equal(new URL(liveUrl).hostname, "127.0.0.1", "Use an isolated loopback bench");
  assert(options["dataset-id"] && /^[a-f0-9]{64}$/.test(coreSha256 || ""),
    "Use --dataset-id and --live-core-sha256 to pin the live browser input");
}
const endpoint = "/api/method/khitmee_ops.api.search.search_items";
const responseRows = "#search-results";
const invoiceRows = "#lines-body";

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

async function armProbe(page, { eventType, key, term, code, target, endpoint, scan }) {
  await page.evaluate((contract) => {
    const { eventType, key, term, code, target, endpoint, scan } = contract;
    const input = document.querySelector("#item-search");
    const container = document.querySelector(target);
    let startedAt;
    let typedAt;
    window.__responsePhase = new Promise((resolve, reject) => {
      function teardown() {
        clearTimeout(alarm);
        observer.disconnect();
        input.removeEventListener(eventType, onInput, true);
        if (scan) input.removeEventListener("input", onTyped, true);
      }
      function onTyped(event) {
        if (event.isTrusted && input.value === term) typedAt = event.timeStamp;
      }
      function onInput(event) {
        if (!event.isTrusted || input.value !== term || (key && event.key !== key)) return;
        input.removeEventListener(eventType, onInput, true);
        startedAt = event.timeStamp;
      }
      const alarm = setTimeout(() => {
        teardown();
        reject(new Error(`Response phase timed out for ${term}`));
      }, 7000);
      const observer = new MutationObserver(() => {
        if (startedAt === undefined || container.hidden || !container.firstElementChild) return;
        const firstCode = container.querySelector("strong");
        if (scan && firstCode?.textContent !== code) return;
        const domAt = performance.now();
        const displayed = scan
          ? Array.from(container.children, (row) => [
            row.querySelector("strong").textContent, row.querySelector(".line-item span").textContent,
            row.querySelector("input").value, row.querySelector(".line-uom").textContent,
            row.querySelector(".line-rate").textContent, row.querySelector(".line-amount").textContent,
          ])
          : Array.from(container.children, (row) => [
            row.querySelector("strong").textContent, row.querySelector(".search-item-main span").textContent,
            row.querySelector(".qty").textContent, row.querySelector(".rate").textContent,
          ]);
        teardown();
        requestAnimationFrame(() => {
          const frameAt = performance.now();
          requestAnimationFrame(() => {
            const nextFrameAt = performance.now();
            const lookups = performance.getEntriesByType("resource").filter((entry) => {
              const url = new URL(entry.name);
              return entry.initiatorType === "fetch" && url.origin === location.origin && url.pathname === endpoint;
            });
            const resources = lookups.filter((entry) =>
              new URL(entry.name).searchParams.get("q") === term && entry.startTime >= (scan ? typedAt : startedAt));
            if (resources.length !== 1) {
              reject(new Error(`Expected exactly one current response for ${term}, got ${resources.length}`));
              return;
            }
            const { name, startTime, requestStart, responseStart, responseEnd, transferSize } = resources[0];
            if (requestStart < startTime || responseStart < requestStart || responseEnd < responseStart || domAt < responseEnd) {
              reject(new Error(`Invalid phase ordering for ${term}`));
              return;
            }
            resolve({
              inputToFetch: startTime - startedAt,
              requestAlreadyStarted: startTime < startedAt,
              fetchQueue: requestStart - startTime,
              wireAndServerToHeaders: responseStart - requestStart,
              responseBody: responseEnd - responseStart,
              responseToDom: domAt - responseEnd,
              responseToFrame: frameAt - responseEnd,
              responseToNextFrame: nextFrameAt - responseEnd,
              inputToNextFrame: nextFrameAt - startedAt,
              otherCompletedLookups: lookups.length - 1,
              transferSize,
              resourceUrl: name,
              displayed,
            });
          });
        });
      });
      observer.observe(container, { childList: true, subtree: true, attributes: true, attributeFilter: ["hidden"] });
      input.addEventListener(eventType, onInput, true);
      if (scan) input.addEventListener("input", onTyped, true);
    });
    // The host still receives rejection when it retrieves the probe result.
    window.__responsePhase.catch(() => {});
    performance.clearResourceTimings();
  }, { eventType, key, term, code, target, endpoint, scan });
}

const money = new Intl.NumberFormat("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 });
const quantity = new Intl.NumberFormat("en-US", { maximumFractionDigits: 3 });

async function trial(page, workflow, index, scope) {
  const scan = workflow === "scan";
  const term = scan ? bench.ean13ForIndex(index) : "KM-000";
  const code = bench.itemCode(index);
  await armProbe(page, {
    eventType: scan ? "keydown" : "input", key: scan ? "Enter" : null,
    term, code, target: scan ? invoiceRows : responseRows, endpoint, scan,
  });
  const responsePromise = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return url.origin === new URL(page.url()).origin && url.pathname === endpoint &&
      url.searchParams.get("q") === term && response.request().method() === "GET";
  });
  const product = scan
    ? await bench.measureBarcodeScan(page, term, 0)
    : await bench.measureSearchRender(page, term);
  const { resourceUrl, displayed, ...phases } = await page.evaluate(() => window.__responsePhase);
  const response = await responsePromise;
  assert.equal(response.status(), 200);
  assert.equal(resourceUrl, response.url(), "Timed resource and validated response differ");
  const url = new URL(resourceUrl);
  for (const [key, expected] of Object.entries(scope)) {
    assert.equal(url.searchParams.get(key), expected, `Unexpected lookup scope for ${key}`);
  }
  const body = await response.body();
  const lookup = JSON.parse(body).message.items;
  assert(lookup.length > 0);
  const rate = (item) => scope.include_rates === "1" ? money.format(Number(item.rate || 0)) : "—";
  if (scan) {
    const first = lookup[0];
    assert.equal(first.item_code, code);
    assert.deepEqual(displayed, [[code, first.item_name || "", "1", first.stock_uom || "", rate(first), rate(first)]]);
    await bench.clearLines(page);
  } else {
    assert.deepEqual(displayed, lookup.map((item) =>
      [item.item_code, item.item_name || "", `Stock ${quantity.format(Number(item.actual_qty || 0))}`, rate(item)]));
    await page.locator("#item-search").fill("");
  }
  return {
    term, productMs: product, phases, request: url.pathname + url.search,
    responseSha256: sha256(body), displaySha256: sha256(JSON.stringify(displayed)),
  };
}

const browser = await bench.launchBrowser();
const trials = [];
let fixture;
try {
  if (!live) fixture = await startCounterFixture({ appRoot, itemCount: 10000, customerCount: 2000 });
  const baseUrl = fixture?.baseUrl || liveUrl;
  const startedAt = new Date().toISOString();
  const profileOrder = options["slow-first"] ? ["throttled", "cpu"] : ["cpu", "throttled"];
  for (const mode of ["sales", "transfer"]) {
    for (const profile of profileOrder) {
      const context = await browser.newContext({ locale: "en-US", timezoneId: "UTC" });
      try {
        if (live) {
          const config = bench.readEnvFile(process.env.BENCH_ENV_FILE);
          const password = process.env.BENCH_ADMIN_PASSWORD || config.ADMIN_PASSWORD;
          assert(password, "Bench admin password missing");
          await bench.loginContext(context, baseUrl, process.env.BENCH_ADMIN_USER || "Administrator", password);
        }
        const page = await context.newPage();
        if (live) {
          const [asset] = await Promise.all([
            page.waitForResponse((response) =>
              new URL(response.url()).pathname === "/assets/khitmee_ops/js/counter_core.js"),
            bench.openCounter(page, baseUrl, `/khitmee_${mode}`),
          ]);
          assert.equal(sha256(await asset.body()), coreSha256, "Live browser core changed");
        } else {
          await bench.openCounter(page, baseUrl, `/khitmee_${mode}`);
        }
        if (mode === "transfer") {
          const source = await page.locator("#warehouse").inputValue();
          const target = await page.locator("#target-warehouse option").evaluateAll((options, source) =>
            options.find((option) => option.value && option.value !== source)?.value, source);
          assert(target, "A distinct target warehouse is required");
          await page.selectOption("#target-warehouse", target);
        }
        const scope = await page.evaluate((showRates) => ({
          warehouse: document.getElementById("warehouse").value,
          price_list: document.getElementById("price-list")?.value ?? null,
          customer: document.getElementById("customer")?.value || null,
          include_rates: showRates ? "1" : "0",
          limit: "10",
        }), mode === "sales");
        const cdp = await context.newCDPSession(page);
        await bench.applyThrottling(cdp, bench.PROFILES[profile]);
        for (let index = 0; index < count; index += 1) {
          const order = index % 2 === 0 ? ["search", "scan"] : ["scan", "search"];
          for (const workflow of order) {
            trials.push({ mode, profile, index, workflow, ...await trial(page, workflow, index, scope) });
          }
        }
      } finally {
        await context.close();
      }
    }
  }
  await writeFile(options.output, JSON.stringify({
    schemaVersion: 1,
    complete: true,
    startedAt,
    completedAt: new Date().toISOString(),
    chrome: browser.version(),
    host: { platform: platform(), release: release(), availableParallelism: availableParallelism() },
    profiles: profileOrder.map((profile) => bench.PROFILES[profile]),
    samplesPerModeProfileWorkflow: count,
    appRoot,
    dataset: fixture?.dataset || options["dataset-id"],
    assetsSha256: fixture?.assetsSha256,
    coreSha256,
    trials,
  }, null, 2) + "\n", { flag: "wx" });
  console.log(JSON.stringify({ output: options.output, trials: trials.length }));
} finally {
  await browser.close();
  await fixture?.close();
}
