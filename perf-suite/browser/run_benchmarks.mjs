#!/usr/bin/env node
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { pipeline } from "node:stream/promises";
import { createGzip } from "node:zlib";
import { expect } from "@playwright/test";
import {
  DEFAULT_BASE_URL,
  PROFILES,
  NetworkTracker,
  applyThrottling,
  clearLines,
  clearThrottling,
  collectGarbage,
  configureCounter,
  ean13ForIndex,
  installProbe,
  itemCode,
  launchBrowser,
  loginContext,
  measureBarcodeScan,
  measureBarcodeRepeat,
  measureKeyboardNavigation,
  measureQuantityIncrement,
  measureSearchRender,
  median,
  metricDelta,
  openCounter,
  percentile,
  performanceMetrics,
  probeSummary,
  readEnvFile,
  resetProbe,
  takeHeapSnapshot,
  measureRenderedAction,
} from "./lib/counter_bench.mjs";
import { createBrowserProcessProbe } from "./lib/process_resources.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "../..");

function usage() {
  console.log(`Usage: node run_benchmarks.mjs [options]

Options:
  --label <name>          Artifact label (default: baseline)
  --url <url>             Benchmark stack URL (default: ${DEFAULT_BASE_URL})
  --profiles <list>       normal,cpu,network,throttled (default: normal,throttled)
  --scenarios <list>      page-load,search,scan,repeat-scan,inflight-scan,keyboard,customers,lines,memory,sustained
  --search-terms <list>  Non-empty item search terms (default: KM-00001,Mekong,Beverage)
  --dataset-id <id>      Seed identity for live benchmark artifacts
  --catalog-items <n>    Contiguous seeded item codes on a live site (default: 512)
  --line-counts <list>    Invoice sizes for the lines scenario (default: 10,50,200)
  --repeat <n>            Fresh browser contexts per profile (default: 1)
  --trace <mode>         standard or off (default: standard)
  --sustained-cycles <n> Invoice build/edit/clear cycles in sustained (default: 12)
  --process-resources    Sample Chromium process CPU and proportional memory in sustained (Linux)
  --fixture              Serve repository assets with deterministic local API fixtures
  --fixture-app-root <path>  App package directory to serve in fixture mode
  --fixture-items <n>    Catalogue size in fixture mode (default: 512)
  --fixture-customers <n> Customer master size in fixture mode (default: 60)
  --headed                Run Chrome headed
  --help                  Show this help

Authentication is read from BENCH_ADMIN_PASSWORD/ADMIN_PASSWORD or perf-suite/docker/.env.
Artifacts are written below perf-suite/results/browser/ and never print credentials.
`);
}

function parseList(value) {
  return String(value || "").split(",").map((entry) => entry.trim()).filter(Boolean);
}

async function gzipArtifact(filePath) {
  if (!filePath || !fs.existsSync(filePath)) return null;
  const gzipPath = `${filePath}.gz`;
  await pipeline(fs.createReadStream(filePath), createGzip({ level: 9 }), fs.createWriteStream(gzipPath));
  fs.unlinkSync(filePath);
  return path.basename(gzipPath);
}

function artifactName(label, profile, scenario, extension) {
  return `${label}-${profile.name}-${scenario}`.replace(/[^A-Za-z0-9_.-]+/g, "-") + extension;
}

async function createHarness(browser, options, profile) {
  const context = await browser.newContext({
    viewport: { width: 1360, height: 850 },
  });
  await loginContext(context, options.baseUrl, options.user, options.password);
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  const network = new NetworkTracker(cdp);
  await network.start();
  await applyThrottling(cdp, profile);
  await installProbe(page);
  return { browser, context, page, cdp, network };
}

async function runMeasuredScenario(harness, outputDir, label, profile, scenario, captureTrace, fn) {
  const { browser, page, cdp, network } = harness;
  network.reset();
  await resetProbe(page);
  await collectGarbage(page, cdp);
  const metricsBefore = await performanceMetrics(cdp);
  const traceFile = captureTrace ? path.join(outputDir, artifactName(label, profile, scenario, ".trace.json")) : null;
  if (traceFile) {
    await browser.startTracing(page, {
      path: traceFile,
      categories: ["devtools.timeline", "v8", "blink", "blink.user_timing", "loading", "disabled-by-default-v8.gc"],
    });
  }
  const started = performance.now();
  let data;
  let durationMs;
  try {
    data = await fn();
    durationMs = performance.now() - started;
    await page.waitForTimeout(120);
  } finally {
    if (traceFile) await browser.stopTracing();
  }
  const metricsAfter = await performanceMetrics(cdp);
  const compressedTrace = traceFile ? await gzipArtifact(traceFile) : null;
  const probe = await probeSummary(page);
  return {
    scenario,
    profile: profile.name,
    durationMs: Number(durationMs.toFixed(2)),
    data,
    metricsBefore: Object.fromEntries(Object.entries(metricsBefore).filter(([, value]) => Number.isFinite(value))),
    // Navigation can replace the renderer and reset Chrome's cumulative counters.
    metricsDelta: scenario.startsWith("page-load-") ? {} : metricDelta(metricsBefore, metricsAfter),
    probe,
    network: network.summary(),
    artifacts: {
      trace: compressedTrace,
    },
  };
}

async function pageLoadScenario(page, url, cold) {
  const clock = await page.evaluate(() => performance.timeOrigin);
  if (cold) await page.goto(url, { waitUntil: "domcontentloaded", timeout: 30_000 });
  else await page.reload({ waitUntil: "domcontentloaded", timeout: 30_000 });
  await expect(page.locator("#item-search")).toBeVisible({ timeout: 15_000 });
  await expect(page.locator("#status")).toContainText(/^Ready\b/, { timeout: 15_000 });
  await page.waitForLoadState("load");
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  return page.evaluate((previousClock) => {
    const navigation = performance.getEntriesByType("navigation")[0];
    const ready = performance.getEntriesByName("counter-ready")[0];
    if (!navigation || performance.timeOrigin === previousClock || !ready) throw new Error("Expected startup and readiness timings");
    return {
      readyMs: ready.startTime,
      firstContentfulPaintMs: performance.getEntriesByName("first-contentful-paint")[0]?.startTime ?? null,
      responseStartMs: navigation.responseStart,
      domContentLoadedMs: navigation.domContentLoadedEventEnd,
      loadMs: navigation.loadEventEnd,
      responseMs: navigation.responseEnd,
      transferBytes: navigation.transferSize,
      encodedBodyBytes: navigation.encodedBodySize,
    };
  }, clock);
}

async function searchScenario(page, terms) {
  const latencies = [];
  for (const term of terms) latencies.push(await measureSearchRender(page, term));
  await page.keyboard.press("Escape");
  await page.locator("#item-search").fill("");
  return {
    terms,
    latenciesMs: latencies.map((value) => Number(value.toFixed(2))),
    medianMs: Number(median(latencies).toFixed(2)),
    p95Ms: Number(percentile(latencies, 95).toFixed(2)),
  };
}

async function scanScenario(page, startIndex = 0, count = 3) {
  const latencies = [];
  let rows = await page.locator("#lines-body tr").count();
  for (let index = startIndex; index < startIndex + count; index += 1) {
    latencies.push(await measureBarcodeScan(page, ean13ForIndex(index), rows));
    rows += 1;
  }
  await clearLines(page);
  return {
    scanned: count,
    latenciesMs: latencies.map((value) => Number(value.toFixed(2))),
    medianMs: Number(median(latencies).toFixed(2)),
    p95Ms: Number(percentile(latencies, 95).toFixed(2)),
    maxMs: Number(Math.max(...latencies).toFixed(2)),
  };
}

async function repeatScanScenario(page) {
  await clearLines(page);
  const barcode = ean13ForIndex(25);
  await measureBarcodeScan(page, barcode, 0);
  const latencies = [];
  for (let qty = 2; qty <= 4; qty += 1) {
    latencies.push(await measureBarcodeRepeat(page, barcode, 0, qty));
  }
  return {
    latenciesMs: latencies.map((value) => Number(value.toFixed(2))),
    medianMs: Number(median(latencies).toFixed(2)),
    maxMs: Number(Math.max(...latencies).toFixed(2)),
  };
}

async function inflightScanScenario(page) {
  await clearLines(page);
  const input = page.locator("#item-search");
  const barcode = ean13ForIndex(70);
  const searchRequests = [];
  const trackRequest = (request) => {
    if (request.url().includes("/api/method/khitmee_ops.api.search.search_items") && request.url().includes(encodeURIComponent(barcode))) {
      searchRequests.push(request.url());
    }
  };
  page.on("request", trackRequest);
  try {
    await input.evaluate((element, term) => {
      function recordOverlap(event) {
        if (event.key !== "Enter") return;
        element.removeEventListener("keydown", recordOverlap, true);
        window.__counterLookupPending = !performance.getEntriesByType("resource").some(
          (entry) => new URL(entry.name).searchParams.get("q") === term,
        );
      }
      element.addEventListener("keydown", recordOverlap, true);
    }, barcode);
    const firstRequest = page.waitForRequest((request) =>
      request.url().includes("/api/method/khitmee_ops.api.search.search_items") && request.url().includes(encodeURIComponent(barcode)),
      { timeout: 7000 },
    );
    await input.pressSequentially(barcode, { delay: 3 });
    await firstRequest;
    const elapsedMs = await measureRenderedAction(page, "rowCountEquals", {
      count: 1, event: "keydown", target: "#item-search", key: "Enter",
    }, () => page.keyboard.press("Enter"));
    await expect(page.locator("#lines-body tr")).toHaveCount(1);
    return {
      latencyMs: Number(elapsedMs.toFixed(2)),
      searchRequestCount: searchRequests.length,
      pendingAtEnter: await page.evaluate(() => window.__counterLookupPending),
    };
  } finally {
    page.off("request", trackRequest);
    await clearLines(page);
  }
}

async function keyboardScenario(page) {
  const latencies = [];
  for (let iteration = 0; iteration < 2; iteration += 1) {
    latencies.push(await measureKeyboardNavigation(page, "KM-000"));
    await page.keyboard.press("Escape");
    await page.locator("#item-search").fill("");
  }
  return {
    latenciesMs: latencies.map((value) => Number(value.toFixed(2))),
    medianMs: Number(median(latencies).toFixed(2)),
    maxMs: Number(Math.max(...latencies).toFixed(2)),
  };
}

async function linesScenario(page, lineCount, itemOffset) {
  const scanLatencies = [];
  const started = performance.now();
  let rows = 0;
  for (let index = 0; index < lineCount; index += 1) {
    scanLatencies.push(await measureBarcodeScan(page, itemCode(itemOffset + index), rows));
    rows += 1;
  }
  const buildMs = performance.now() - started;
  await expect(page.locator("#lines-body tr")).toHaveCount(lineCount);
  const quantityIncrementMs = await measureQuantityIncrement(page);
  const rowNodeCount = await page.locator("#lines-body tr").count();
  const domNodeCount = await page.evaluate(() => document.getElementsByTagName("*").length);
  const removeFirstMs = await measureRenderedAction(page, "rowCountEquals", {
    count: lineCount - 1, event: "click", target: 'button[data-action="remove"]',
  }, () => page.locator('#lines-body tr[data-index="0"] button[data-action="remove"]').click());
  return {
    lineCount,
    buildMs: Number(buildMs.toFixed(2)),
    scanLatenciesMs: scanLatencies.map((value) => Number(value.toFixed(2))),
    scanMedianMs: Number(median(scanLatencies).toFixed(2)),
    scanP95Ms: Number(percentile(scanLatencies, 95).toFixed(2)),
    scanMaxMs: Number(Math.max(...scanLatencies).toFixed(2)),
    quantityIncrementMs: Number(quantityIncrementMs.toFixed(2)),
    removeFirstMs: Number(removeFirstMs.toFixed(2)),
    rowNodeCount,
    domNodeCount,
    rowsPerSecond: Number((lineCount / (buildMs / 1000)).toFixed(2)),
  };
}

async function customerScenario(page) {
  const input = page.locator("#customer-search");
  const query = "Khit Customer 0059";
  const elapsedMs = await measureRenderedAction(page, "customerOption", {
    value: "KM-CUST-0059", event: "input", target: "#customer-search", inputValue: query,
  }, () => input.fill(query));
  const optionCount = await page.locator("#customer option").count();
  await input.fill("");
  await expect(page.locator('#customer option[value="KM-CUST-0002"]')).toBeAttached();
  await page.locator("#item-search").focus();
  return { latencyMs: Number(elapsedMs.toFixed(2)), optionCount };
}

async function sustainedScenario(page, cdp, cycles, lineCount, catalogItems, processProbe) {
  const heapAtStart = (await performanceMetrics(cdp)).JSHeapUsedSize;
  const series = [];
  const processStart = processProbe?.capture();
  const processCycles = [];
  for (let cycle = 0; cycle < cycles; cycle += 1) {
    const latencies = [];
    for (let line = 0; line < lineCount; line += 1) {
      const index = (cycle * lineCount + line) % catalogItems;
      latencies.push(await measureBarcodeScan(page, itemCode(index), line));
    }
    const quantityIncrementMs = await measureQuantityIncrement(page);
    const fullHeapBytes = (await performanceMetrics(cdp)).JSHeapUsedSize;
    const full = processProbe?.capture();
    await clearLines(page);
    const clearedHeapBytes = (await performanceMetrics(cdp)).JSHeapUsedSize;
    if (processProbe) {
      await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      processCycles.push({ cycle: cycle + 1, full, afterClear: processProbe.capture() });
    }
    series.push({ cycle: cycle + 1, scanLatenciesMs: latencies, quantityIncrementMs, fullHeapBytes, clearedHeapBytes });
  }
  const maxSampledHeapBytes = Math.max(heapAtStart, ...series.flatMap((row) => [row.fullHeapBytes, row.clearedHeapBytes]));
  await collectGarbage(page, cdp);
  const postGcHeapBytes = (await performanceMetrics(cdp)).JSHeapUsedSize;
  const browserProcess = processProbe?.summarize(processStart, processCycles, processProbe.capture());
  const scans = series.flatMap((row) => row.scanLatenciesMs);
  return {
    lineCount,
    cycles,
    scanMedianMs: Number(median(scans).toFixed(2)),
    scanP95Ms: Number(percentile(scans, 95).toFixed(2)),
    firstCycleP95Ms: Number(percentile(series[0].scanLatenciesMs, 95).toFixed(2)),
    lastCycleP95Ms: Number(percentile(series.at(-1).scanLatenciesMs, 95).toFixed(2)),
    maxSampledHeapBytes,
    postGcGrowthBytes: postGcHeapBytes - heapAtStart,
    ...(browserProcess && { browserProcess }),
    series,
  };
}

async function memoryScenario(page, cdp, outputDir, label, profile) {
  const heapBeforeFile = path.join(outputDir, artifactName(label, profile, "memory-before", ".heapsnapshot"));
  const heapAfterFile = path.join(outputDir, artifactName(label, profile, "memory-after", ".heapsnapshot"));
  await clearLines(page);
  await collectGarbage(page, cdp);
  const beforeMetrics = await performanceMetrics(cdp);
  await takeHeapSnapshot(cdp, heapBeforeFile);
  const heapSeries = [{ cycle: 0, jsHeapUsedSize: beforeMetrics.JSHeapUsedSize || 0 }];

  for (let cycle = 1; cycle <= 6; cycle += 1) {
    let rows = 0;
    for (let index = 0; index < 10; index += 1) {
      await measureBarcodeScan(page, itemCode((cycle - 1) * 10 + index), rows);
      rows += 1;
    }
    await clearLines(page);
    await collectGarbage(page, cdp);
    await page.waitForTimeout(100);
    const metrics = await performanceMetrics(cdp);
    heapSeries.push({ cycle, jsHeapUsedSize: metrics.JSHeapUsedSize || 0 });
  }

  await takeHeapSnapshot(cdp, heapAfterFile);
  const afterMetrics = await performanceMetrics(cdp);
  const growth = (afterMetrics.JSHeapUsedSize || 0) - (beforeMetrics.JSHeapUsedSize || 0);
  return {
    cycles: 6,
    itemsPerCycle: 10,
    heapSeries,
    heapGrowthBytes: Math.round(growth),
    heapGrowthRatio: beforeMetrics.JSHeapUsedSize ? Number((afterMetrics.JSHeapUsedSize / beforeMetrics.JSHeapUsedSize).toFixed(3)) : null,
    artifacts: {
      heapBefore: path.basename(heapBeforeFile),
      heapAfter: path.basename(heapAfterFile),
    },
  };
}

function positiveInteger(value, option) {
  const number = Number(value);
  if (!Number.isSafeInteger(number) || number < 1) throw new Error(`Expected a positive integer for ${option}`);
  return number;
}

function gitCommit(directory) {
  try {
    return execFileSync("git", ["-C", directory, "rev-parse", "HEAD"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
  } catch {
    return null;
  }
}

async function main() {
  const { values } = parseArgs({
    options: {
      label: { type: "string", default: "baseline" },
      url: { type: "string", default: process.env.BENCH_URL || DEFAULT_BASE_URL },
      profiles: { type: "string", default: "normal,throttled" },
      scenarios: { type: "string", default: "search,scan,repeat-scan,inflight-scan,keyboard,lines,memory" },
      "line-counts": { type: "string", default: "10,50,200" },
      "search-terms": { type: "string", default: "KM-00001,Mekong,Beverage" },
      "dataset-id": { type: "string" },
      "catalog-items": { type: "string", default: "512" },
      repeat: { type: "string", default: "1" },
      trace: { type: "string", default: "standard" },
      "sustained-cycles": { type: "string", default: "12" },
      "process-resources": { type: "boolean", default: false },
      fixture: { type: "boolean", default: false },
      "fixture-app-root": { type: "string" },
      "fixture-items": { type: "string", default: "512" },
      "fixture-customers": { type: "string", default: "60" },
      headed: { type: "boolean", default: false },
      help: { type: "boolean", default: false },
    },
  });
  if (values.help) {
    usage();
    return;
  }

  const requestedProfiles = parseList(values.profiles);
  const profiles = requestedProfiles.map((name) => {
    const profile = Object.hasOwn(PROFILES, name) ? PROFILES[name] : Object.values(PROFILES).find((entry) => entry.name === name);
    if (!profile) throw new Error(`Unknown profile ${name}`);
    return profile;
  });
  const scenarios = parseList(values.scenarios);
  const validScenarios = new Set(["page-load", "search", "scan", "repeat-scan", "inflight-scan", "keyboard", "customers", "lines", "memory", "sustained"]);
  if (!profiles.length || new Set(profiles).size !== profiles.length) throw new Error("Expected distinct benchmark profiles");
  if (!scenarios.length || new Set(scenarios).size !== scenarios.length || scenarios.some((name) => !validScenarios.has(name))) {
    throw new Error("Expected distinct known benchmark scenarios");
  }
  if (values["process-resources"] && !scenarios.includes("sustained")) {
    throw new Error("--process-resources requires the sustained scenario");
  }
  if (!["standard", "off"].includes(values.trace)) throw new Error("Expected --trace standard or off");
  if (!/^[A-Za-z0-9][A-Za-z0-9_.-]*$/.test(values.label)) throw new Error("Expected a filesystem-safe --label");
  const lineCounts = parseList(values["line-counts"]).map((value) => positiveInteger(value, "--line-counts"));
  if (!lineCounts.length || new Set(lineCounts).size !== lineCounts.length) throw new Error("Expected distinct line counts");
  const searchTerms = parseList(values["search-terms"]);
  if (!searchTerms.length || new Set(searchTerms).size !== searchTerms.length) throw new Error("Expected distinct search terms");
  const repeat = positiveInteger(values.repeat, "--repeat");
  const sustainedCycles = positiveInteger(values["sustained-cycles"], "--sustained-cycles");
  const envFile = readEnvFile(path.join(repoRoot, "perf-suite/docker/.env"));
  const options = {
    baseUrl: values.url,
    user: process.env.BENCH_ADMIN_USER || "Administrator",
    password: process.env.BENCH_ADMIN_PASSWORD || process.env.ADMIN_PASSWORD || envFile.ADMIN_PASSWORD,
  };
  if (!values.fixture && !options.password) throw new Error("Admin password is unavailable; expected BENCH_ADMIN_PASSWORD or perf-suite/docker/.env");
  if (values.fixture && values["dataset-id"]) throw new Error("--dataset-id is for live targets");
  if (!values.fixture && values["fixture-app-root"]) throw new Error("--fixture-app-root requires --fixture");
  const configuredUrl = new URL(options.baseUrl);
  if (configuredUrl.username || configuredUrl.password || configuredUrl.search || configuredUrl.hash) {
    throw new Error("Benchmark URL must omit credentials, query parameters and fragments");
  }

  const createdAt = new Date().toISOString();
  const timestamp = createdAt.replace(/[:.]/g, "-");
  const outputDir = path.join(repoRoot, "perf-suite/results/browser", `${timestamp}-${values.label}`);
  fs.mkdirSync(outputDir, { recursive: true });
  const outputFile = path.join(outputDir, "benchmark.json");
  const results = [];
  const appRoot = values["fixture-app-root"] || path.join(repoRoot, "apps/khitmee_ops/khitmee_ops");
  let fixture;
  let browser;
  try {
    if (values.fixture) {
      const { startCounterFixture } = await import("./lib/counter_fixture.mjs");
      fixture = await startCounterFixture({
        appRoot,
        itemCount: positiveInteger(values["fixture-items"], "--fixture-items"),
        customerCount: positiveInteger(values["fixture-customers"], "--fixture-customers"),
      });
      options.baseUrl = fixture.baseUrl;
      options.user = "fixture";
      options.password = "fixture";
    }
    const catalogItems = fixture?.dataset.itemCount ?? positiveInteger(values["catalog-items"], "--catalog-items");
    if (scenarios.includes("lines") && lineCounts.reduce((sum, count) => sum + count, 0) > catalogItems) {
      throw new Error("Invoice sizes exceed the available contiguous item codes");
    }
    if (scenarios.includes("sustained") && lineCounts[0] > catalogItems) throw new Error("Sustained invoice exceeds the item count");
    browser = await launchBrowser({ headless: !values.headed });
    const processProbe = values["process-resources"] ? await createBrowserProcessProbe(browser) : null;
    const output = {
      meta: {
        schemaVersion: 2,
        label: values.label,
        createdAt,
        target: fixture ? "browser-fixture" : "live-site",
        baseUrl: options.baseUrl,
        dataset: fixture?.dataset ?? values["dataset-id"] ?? null,
        catalogItems,
        fixtureAssetsSha256: fixture?.assetsSha256 ?? null,
        browserVersion: browser.version(),
        host: { platform: os.platform(), arch: os.arch(), cpu: os.cpus()[0]?.model, availableCpus: os.availableParallelism() },
        headless: !values.headed,
        trace: values.trace,
        repeat,
        profiles: profiles.map((profile) => profile.name),
        scenarios,
        lineCounts,
        searchTerms,
        sustainedCycles,
        ...(processProbe && { processResources: { accountingSha256: processProbe.accountingSha256 } }),
        gitCommit: process.env.GIT_COMMIT || gitCommit(fixture ? appRoot : repoRoot),
      },
      complete: false,
      results,
    };
    const writeOutput = () => {
      const temporary = `${outputFile}.tmp`;
      fs.writeFileSync(temporary, `${JSON.stringify(output, null, 2)}\n`);
      fs.renameSync(temporary, outputFile);
    };

    for (const profile of profiles) {
      for (let iteration = 1; iteration <= repeat; iteration += 1) {
        const harness = await createHarness(browser, options, profile);
        try {
          const iterationSuffix = repeat > 1 ? `-r${iteration}` : "";
          const measure = async (name, trace, fn) => {
            const result = await runMeasuredScenario(
              harness, outputDir, values.label + iterationSuffix, profile, name, trace && values.trace === "standard", fn,
            );
            results.push({ ...result, iteration });
            writeOutput();
          };
          if (scenarios.includes("page-load")) {
            for (const temperature of ["cold", "warm"]) {
              await measure(`page-load-${temperature}`, true, () =>
                pageLoadScenario(harness.page, `${options.baseUrl}/khitmee_sales`, temperature === "cold"),
              );
            }
            await configureCounter(harness.page);
          } else {
            await openCounter(harness.page, options.baseUrl);
          }
          if (scenarios.includes("search")) {
            await measure("search", true, () => searchScenario(harness.page, searchTerms));
          }
          if (scenarios.includes("scan")) {
            await measure("scan", true, () => scanScenario(harness.page));
          }
          if (scenarios.includes("repeat-scan")) {
            await measure("repeat-scan", true, () => repeatScanScenario(harness.page));
          }
          if (scenarios.includes("inflight-scan")) {
            await measure("inflight-scan", true, () => inflightScanScenario(harness.page));
          }
          if (scenarios.includes("keyboard")) {
            await measure("keyboard", false, () => keyboardScenario(harness.page));
          }
          if (scenarios.includes("customers")) {
            await measure("customers", false, () => customerScenario(harness.page));
          }
          if (scenarios.includes("lines")) {
            let itemOffset = 0;
            for (const count of lineCounts) {
              await clearLines(harness.page);
              await measure(`lines-${count}`, count >= 200, () => linesScenario(harness.page, count, itemOffset));
              itemOffset += count;
            }
          }
          if (scenarios.includes("memory")) {
            await measure("memory", false, () => memoryScenario(harness.page, harness.cdp, outputDir, values.label + iterationSuffix, profile));
          }
          if (scenarios.includes("sustained")) {
            // Clear the previous basket before the scenario collects its baseline heap.
            await clearLines(harness.page);
            await measure("sustained", true, () => sustainedScenario(
              harness.page, harness.cdp, sustainedCycles, lineCounts[0], catalogItems, processProbe,
            ));
          }
        } finally {
          await clearThrottling(harness.cdp);
          await harness.context.close();
        }
      }
    }

    output.complete = true;
    writeOutput();
    console.log(JSON.stringify({
      outputDir,
      benchmark: outputFile,
      scenarios: results.map((result) => ({
        scenario: result.scenario,
        profile: result.profile,
        durationMs: result.durationMs,
        key: result.data.medianMs ?? result.data.scanMedianMs ?? result.data.buildMs ?? result.data.heapGrowthBytes ?? result.data.readyMs ?? result.data.latencyMs ?? result.data.loadMs ?? null,
        apiRequests: result.network.apiRequestCount,
        apiBytes: result.network.apiEncodedBytes,
        scriptDeltaMs: result.metricsDelta.ScriptDuration,
        layoutDeltaMs: result.metricsDelta.LayoutDuration,
        nodesDelta: result.metricsDelta.Nodes,
        mutationRecords: result.probe.mutationRecords,
        longTaskTotalMs: result.probe.longTaskTotalMs,
      })),
    }, null, 2));
  } finally {
    try {
      await browser?.close();
    } finally {
      await fixture?.close();
    }
  }
}

main().catch((error) => {
  console.error(error.stack || error.message || String(error));
  process.exit(1);
});
