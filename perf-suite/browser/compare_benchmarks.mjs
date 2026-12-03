#!/usr/bin/env node
import fs from "node:fs";
import { parseArgs } from "node:util";

const comparableFields = [
  "schemaVersion", "target", "dataset", "catalogItems", "browserVersion", "host", "headless",
  "trace", "repeat", "profiles", "scenarios", "lineCounts", "searchTerms", "sustainedCycles", "processResources",
];
const browserProcessMetrics = new Set(["browserCpuSeconds", "maxSampledBrowserPssKiB", "postGcBrowserPssKiB"]);

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

function readBenchmark(file) {
  const data = JSON.parse(fs.readFileSync(file, "utf8"));
  assert(data.meta && Array.isArray(data.results) && data.results.length > 0, `Empty benchmark: ${file}`);
  if (data.meta.schemaVersion === 2) {
    assert(data.complete === true, `Incomplete benchmark: ${file}`);
    validateCoverage(data, file);
  }
  const byScenario = new Map();
  for (const result of data.results) {
    const id = `${result.profile}:${result.scenario}`;
    if (!byScenario.has(id)) byScenario.set(id, []);
    byScenario.get(id).push(result);
  }
  return { meta: data.meta, byScenario };
}

function validateCoverage(data, file) {
  const { profiles, scenarios, lineCounts, repeat, processResources } = data.meta;
  assert(Number.isSafeInteger(repeat) && repeat > 0, `Invalid repeat count: ${file}`);
  if (processResources !== undefined) {
    assert(scenarios.includes("sustained") && /^[a-f0-9]{64}$/.test(processResources?.accountingSha256 ?? ""),
      `Invalid Chromium process resource metadata: ${file}`);
  }
  const scenarioNames = scenarios.flatMap((scenario) => {
    if (scenario === "page-load") return ["page-load-cold", "page-load-warm"];
    if (scenario === "lines") return lineCounts.map((count) => `lines-${count}`);
    return [scenario];
  });
  assert(profiles.length * scenarioNames.length * repeat === data.results.length, `Wrong total sample count: ${file}`);
  const expected = new Set();
  for (const profile of profiles) {
    for (const scenario of scenarioNames) {
      for (let iteration = 1; iteration <= repeat; iteration += 1) {
        expected.add(JSON.stringify([profile, scenario, iteration]));
      }
    }
  }
  for (const result of data.results) {
    const id = JSON.stringify([result.profile, result.scenario, result.iteration]);
    assert(expected.delete(id), `Unexpected or duplicate sample ${id}: ${file}`);
    if (processResources && result.scenario === "sustained") {
      const { cpuSeconds, maxSampledPssKiB, postGcPssKiB } = result.data?.browserProcess ?? {};
      const complete = Number.isFinite(cpuSeconds) && cpuSeconds >= 0 &&
        Number.isFinite(postGcPssKiB) && postGcPssKiB > 0 &&
        Number.isFinite(maxSampledPssKiB) && maxSampledPssKiB >= postGcPssKiB;
      assert(complete, `Incomplete Chromium process resources for ${id}: ${file}`);
    }
  }
  assert(expected.size === 0, `Missing samples: ${file}`);
}

function project(result) {
  const { data, metricsDelta: metrics, network, probe } = result;
  return {
    durationMs: result.durationMs,
    interactionMs: data.readyMs ?? data.medianMs ?? data.scanMedianMs ?? data.latencyMs ?? data.loadMs,
    interactionP95Ms: data.p95Ms ?? data.scanP95Ms,
    inflightOverlap: typeof data.pendingAtEnter === "boolean" ? Number(data.pendingAtEnter) : undefined,
    responseStartMs: data.responseStartMs,
    firstContentfulPaintMs: data.firstContentfulPaintMs,
    quantityIncrementMs: data.quantityIncrementMs,
    removeFirstMs: data.removeFirstMs,
    firstCycleP95Ms: data.firstCycleP95Ms,
    lastCycleP95Ms: data.lastCycleP95Ms,
    requestCount: network.requestCount,
    transferredBytes: network.encodedBytes,
    failedCount: network.failedCount,
    apiRequests: network.apiRequestCount,
    apiBytes: network.apiEncodedBytes,
    cacheHits: network.cacheHits,
    mutationRecords: probe.mutationRecords,
    layoutCount: metrics.LayoutCount,
    layoutMs: metrics.LayoutDuration,
    scriptMs: metrics.ScriptDuration,
    styleMs: metrics.RecalcStyleDuration,
    mainThreadTaskMs: metrics.TaskDuration,
    longTaskMs: probe.longTaskTotalMs,
    longestTaskMs: probe.longestTaskMs,
    heapGrowthBytes: data.postGcGrowthBytes ?? data.heapGrowthBytes,
    maxSampledHeapBytes: data.maxSampledHeapBytes,
    browserCpuSeconds: data.browserProcess?.cpuSeconds,
    maxSampledBrowserPssKiB: data.browserProcess?.maxSampledPssKiB,
    postGcBrowserPssKiB: data.browserProcess?.postGcPssKiB,
  };
}

function summarize(samples) {
  const results = samples.map(project);
  const stats = {};
  for (const name of Object.keys(results[0])) {
    const values = results.map((result) => result[name]).sort((a, b) => a - b);
    if (!values.every(Number.isFinite)) continue;
    const middle = Math.floor(values.length / 2);
    stats[name] = {
      median: values.length % 2 ? values[middle] : (values[middle - 1] + values[middle]) / 2,
      p95: values[Math.ceil(values.length * 0.95) - 1],
    };
  }
  return stats;
}

function compare(before, after) {
  for (const field of comparableFields) {
    assert(JSON.stringify(before.meta[field]) === JSON.stringify(after.meta[field]), `Benchmark metadata differs: ${field}`);
  }
  assert(before.byScenario.size === after.byScenario.size, "Benchmark scenario sets differ");
  return [...before.byScenario].map(([id, beforeGroup]) => {
    const afterGroup = after.byScenario.get(id);
    assert(afterGroup?.length === beforeGroup.length, `Missing or unequal samples: ${id}`);
    return { scenario: id, samples: beforeGroup.length, before: summarize(beforeGroup), after: summarize(afterGroup) };
  });
}

function judge(rows, criteria) {
  assert(Number.isSafeInteger(criteria.minimumSamples) && criteria.minimumSamples > 1, "Gate requires minimumSamples greater than one");
  assert(Array.isArray(criteria.checks) && criteria.checks.length > 0, "Gate requires checks");
  assert(criteria.checks.some((check) => check.maxRelativeChangePct < 0 || check.maxAbsoluteChange < 0), "Gate requires a target improvement");
  return criteria.checks.map((check) => {
    const { scenario, metric, stat = "median", maxRelativeChangePct, maxAbsoluteChange } = check;
    assert(stat === "median" || stat === "p95", `Unknown statistic: ${stat}`);
    const relative = maxRelativeChangePct !== undefined;
    assert(relative !== (maxAbsoluteChange !== undefined), `Specify one change limit for ${scenario}/${metric}`);
    const limit = relative ? maxRelativeChangePct : maxAbsoluteChange;
    assert(Number.isFinite(limit), `Invalid change limit for ${scenario}/${metric}`);
    const row = rows.find((entry) => entry.scenario === scenario);
    assert(row?.samples >= criteria.minimumSamples, `Insufficient samples for ${scenario}`);
    const before = row.before[metric]?.[stat];
    const after = row.after[metric]?.[stat];
    assert(Number.isFinite(before) && Number.isFinite(after), `Missing metric for ${scenario}/${metric}`);
    assert(!relative || before > 0, `Relative comparison requires a positive baseline for ${scenario}/${metric}`);
    const change = relative ? (after - before) / before * 100 : after - before;
    return { ...check, stat, before, after, change, pass: change <= limit };
  });
}

try {
  const { values, positionals } = parseArgs({ options: { gate: { type: "string" } }, allowPositionals: true });
  assert(positionals.length === 2, "usage: node compare_benchmarks.mjs <before.json> <after.json> [--gate <criteria.json>]");
  const [beforePath, afterPath] = positionals;
  const before = readBenchmark(beforePath);
  const after = readBenchmark(afterPath);
  const rows = compare(before, after);
  let checks = null;
  if (values.gate) {
    assert(before.meta.schemaVersion === 2 && before.meta.trace === "off", "Gate requires complete timing runs with --trace off");
    assert(before.meta.dataset != null, "Gate requires a fixture dataset or explicit live --dataset-id");
    const criteria = JSON.parse(fs.readFileSync(values.gate, "utf8"));
    if (before.meta.processResources) {
      assert(criteria.checks?.every(({ metric }) => browserProcessMetrics.has(metric)),
        "Use uninstrumented runs for timing and other resource gates");
    }
    checks = judge(rows, criteria);
  }
  console.log(JSON.stringify({ before: beforePath, after: afterPath, rows, checks }, null, 2));
  if (checks?.some((check) => !check.pass)) process.exitCode = 1;
} catch (error) {
  console.error(error.message);
  process.exitCode = 2;
}
