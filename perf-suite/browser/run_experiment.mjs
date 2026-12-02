#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual, parseArgs } from "node:util";

const browserDir = path.dirname(fileURLToPath(import.meta.url));
const resultsDir = path.resolve(browserDir, "../results/browser");
const wrapperOptions = {
  "baseline-app-root": { type: "string" },
  "candidate-app-root": { type: "string" },
  pairs: { type: "string", default: "2" },
  label: { type: "string", default: "experiment" },
  gate: { type: "string" },
  help: { type: "boolean" },
};
const benchmarkOptions = {
  profiles: { type: "string" },
  scenarios: { type: "string" },
  "search-terms": { type: "string" },
  "line-counts": { type: "string" },
  "sustained-cycles": { type: "string" },
  "process-resources": { type: "boolean" },
  "fixture-items": { type: "string" },
  "fixture-customers": { type: "string" },
  headed: { type: "boolean" },
};

function usage() {
  console.log(`Usage: node run_experiment.mjs --baseline-app-root <path> --candidate-app-root <path> [--pairs <n>] [--label <name>] [--gate <criteria.json>] [-- <benchmark options>]

Each app root contains the khitmee_ops package's www/ and public/ directories.
Pairs alternate baseline-first and candidate-first, with a minimum of two pairs (default: 2).
Shared benchmark options: ${Object.keys(benchmarkOptions).map((name) => `--${name}`).join(", ")}.
Individual and combined benchmark JSON files are retained under perf-suite/results/browser/.
`);
}

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

function parseOptions(args, options) {
  const { values, tokens } = parseArgs({ args, options, tokens: true });
  const names = tokens.map((token) => token.name);
  assert(names.every(Boolean) && new Set(names).size === names.length, "Expected distinct options");
  return values;
}

function appRoot(input, option) {
  assert(input, `Required option: --${option}`);
  const directory = fs.realpathSync(input);
  fs.accessSync(path.join(directory, "www/khitmee_sales.html"), fs.constants.R_OK);
  fs.accessSync(path.join(directory, "public/js/counter_core.js"), fs.constants.R_OK);
  return directory;
}

function runNode(script, args) {
  const env = { ...process.env };
  delete env.GIT_COMMIT; // Let the benchmark identify each app checkout independently.
  delete env.BENCH_URL;
  const result = spawnSync(process.execPath, [path.join(browserDir, script), ...args], {
    env,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "inherit"],
    maxBuffer: 16 * 1024 * 1024,
  });
  if (result.error) throw result.error;
  assert(result.status !== null, `${script} terminated with signal ${result.signal}`);
  return result;
}

function measure(side, pair, position, label, args) {
  const run = runNode("run_benchmarks.mjs", [
    "--fixture", "--fixture-app-root", side.root, "--trace", "off", "--repeat", "1",
    "--label", `${label}-${side.name}-${pair}`, ...args,
  ]);
  assert(run.status === 0, `Benchmark failed for ${side.name} in pair ${pair} (exit ${run.status})`);
  assert(run.stdout.trim(), `Benchmark produced no summary for ${side.name} in pair ${pair}`);
  const { benchmark } = JSON.parse(run.stdout);
  assert(typeof benchmark === "string" && path.isAbsolute(benchmark), "Missing benchmark artifact path");
  const data = JSON.parse(fs.readFileSync(benchmark, "utf8"));
  assert(data.complete === true && Array.isArray(data.results) && data.results.length > 0, `Incomplete benchmark: ${benchmark}`);
  const { schemaVersion, target, trace, repeat, fixtureAssetsSha256 } = data.meta;
  assert(schemaVersion === 2 && target === "browser-fixture" && trace === "off" && repeat === 1, `Unexpected benchmark settings: ${benchmark}`);
  assert(typeof fixtureAssetsSha256 === "string" && /^[a-f0-9]{64}$/.test(fixtureAssetsSha256), `Missing fixture asset hash: ${benchmark}`);
  assert(data.results.every((result) => result.iteration === 1), `Invalid benchmark iteration: ${benchmark}`);
  const scenarios = new Set(data.results.map(({ profile, scenario }) => `${profile}:${scenario}`));
  assert(scenarios.size === data.results.length, `Duplicate benchmark scenarios: ${benchmark}`);
  console.error(`${side.name} pair ${pair}: ${benchmark}`);
  return { data, scenarios, source: { pair, position, benchmark } };
}

function comparableMetadata({ label, createdAt, baseUrl, gitCommit, fixtureAssetsSha256, ...settings }) {
  return settings;
}

function combine(outputDir, side, pairs, createdAt) {
  const { baseUrl, ...meta } = side.runs[0].data.meta;
  const output = path.join(outputDir, `${side.name}.json`);
  fs.writeFileSync(output, `${JSON.stringify({
    meta: {
      ...meta,
      label: side.name,
      createdAt,
      repeat: pairs,
      appRoot: side.root,
    },
    complete: true,
    sources: side.runs.map(({ source }) => source),
    results: side.runs.flatMap(({ data, source }) => data.results.map((result) => ({
      ...result, iteration: source.pair, sourceBenchmark: source.benchmark,
    }))),
  }, null, 2)}\n`);
  return output;
}

function main(args) {
  const divider = args.indexOf("--");
  const options = parseOptions(divider < 0 ? args : args.slice(0, divider), wrapperOptions);
  if (options.help) return usage();
  const forwardedArgs = divider < 0 ? [] : args.slice(divider + 1);
  parseOptions(forwardedArgs, benchmarkOptions);
  const pairs = Number(options.pairs);
  assert(/^\d+$/.test(options.pairs) && Number.isSafeInteger(pairs) && pairs >= 2, "--pairs must be an integer of at least 2");
  assert(/^[A-Za-z0-9][A-Za-z0-9_.-]*$/.test(options.label), "Expected a filesystem-safe --label");
  const baseline = { name: "baseline", root: appRoot(options["baseline-app-root"], "baseline-app-root"), runs: [] };
  const candidate = { name: "candidate", root: appRoot(options["candidate-app-root"], "candidate-app-root"), runs: [] };
  assert(baseline.root !== candidate.root, "Choose distinct baseline and candidate app roots");
  const gate = options.gate === undefined ? null : fs.readFileSync(options.gate, "utf8");
  if (gate !== null) JSON.parse(gate);

  const createdAt = new Date().toISOString();
  const prefix = `${createdAt.replace(/[:.]/g, "-")}-${options.label}-`;
  fs.mkdirSync(resultsDir, { recursive: true });
  const outputDir = fs.mkdtempSync(path.join(resultsDir, prefix));
  const runLabel = `${options.label}-${path.basename(outputDir).slice(-6)}`;
  const gatePath = path.join(outputDir, "gate.json");
  if (gate !== null) fs.writeFileSync(gatePath, gate);
  console.error(`Experiment artifacts: ${outputDir}`);

  for (let pair = 1; pair <= pairs; pair += 1) {
    const order = pair % 2 === 1 ? [baseline, candidate] : [candidate, baseline];
    for (const [index, side] of order.entries()) {
      const run = measure(side, pair, index + 1, runLabel, forwardedArgs);
      const reference = baseline.runs[0] || run;
      assert(isDeepStrictEqual(comparableMetadata(run.data.meta), comparableMetadata(reference.data.meta)),
        `Benchmark settings changed: ${run.source.benchmark}`);
      assert(isDeepStrictEqual(run.scenarios, reference.scenarios), `Missing or changed benchmark scenarios: ${run.source.benchmark}`);
      const previous = side.runs[0]?.data.meta;
      const sameApp = !previous || (run.data.meta.gitCommit === previous.gitCommit &&
        run.data.meta.fixtureAssetsSha256 === previous.fixtureAssetsSha256);
      assert(sameApp, `App input changed during experiment: ${run.source.benchmark}`);
      side.runs.push(run);
    }
  }

  const comparisonArgs = [combine(outputDir, baseline, pairs, createdAt), combine(outputDir, candidate, pairs, createdAt)];
  if (gate !== null) comparisonArgs.push("--gate", gatePath);
  const comparison = runNode("compare_benchmarks.mjs", comparisonArgs);
  if (comparison.stdout) {
    fs.writeFileSync(path.join(outputDir, "comparison.json"), comparison.stdout);
    process.stdout.write(comparison.stdout);
  }
  return comparison.status;
}

try {
  process.exitCode = main(process.argv.slice(2));
} catch (error) {
  console.error(error.message);
  process.exitCode = 2;
}
