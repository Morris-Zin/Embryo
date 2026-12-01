#!/usr/bin/env node
/* Native sales-voucher input/startup/memory benchmark for contract-scoped evidence. */
import fs from 'node:fs/promises';
import path from 'node:path';
import { spawn } from 'node:child_process';

function arg(name, fallback = '') { const i = process.argv.indexOf('--' + name); return i >= 0 ? process.argv[i + 1] : fallback; }
const exe = path.resolve(arg('exe', 'desktop-frontend/target/debug/khitmee-desktop'));
const out = path.resolve(arg('out', 'desktop-frontend/evidence/benchmarks/sales-voucher-performance.json'));
const iterations = Number(arg('iterations', '20'));
const maxP95Ms = Number(arg('max-p95-ms', '50'));
const maxStartupMs = Number(arg('max-startup-ms', '1500'));
const maxIdleMemoryBytes = Number(arg('max-idle-memory-bytes', String(256 * 1024 * 1024)));
const port = Number(arg('port', '49391'));
let nextId = 1;
const special = { Enter: '\n' };
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function rpc(method, params = {}) {
  const response = await fetch(`http://127.0.0.1:${port}/mcp`, { method: 'POST', headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream' }, body: JSON.stringify({ jsonrpc: '2.0', id: nextId++, method, params }) });
  const text = await response.text();
  const data = text.startsWith('data:') || text.startsWith('event:') ? text.split('\n').filter((line) => line.startsWith('data:')).map((line) => line.slice(5).trim()).join('\n') : text;
  const parsed = JSON.parse(data);
  if (parsed.error) throw new Error(JSON.stringify(parsed.error));
  return parsed.result;
}
function structured(result) { if (result.structuredContent) return result.structuredContent; const text = result.content?.find((x) => x.type === 'text')?.text; try { return JSON.parse(text); } catch { return result; } }
async function call(name, args = {}) { const result = await rpc('tools/call', { name, arguments: args }); if (result.isError) throw new Error(`${name}: ${JSON.stringify(result)}`); return structured(result); }
async function ready() { try { await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'sales-voucher-benchmark', version: '1' } }); return true; } catch { return false; } }
async function memoryBytes(pid) { try { const status = await fs.readFile(`/proc/${pid}/status`, 'utf8'); const line = status.split('\n').find((row) => row.startsWith('VmRSS:')); return line ? Number(line.split(/\s+/)[1]) * 1024 : null; } catch { return null; } }
function percentile(values, p) { const sorted = [...values].sort((a, b) => a - b); return sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * p / 100) - 1)] || 0; }
async function start(rows) {
  const env = { ...process.env, SLINT_BACKEND: process.env.SLINT_BACKEND || 'headless', SLINT_MCP_PORT: String(port), SLINT_EMIT_DEBUG_INFO: '1', KHITMEE_CATALOG_ROWS: String(rows), KHITMEE_INVOICE_ROWS: '1000' };
  const started = performance.now();
  const child = spawn(exe, { cwd: path.resolve('desktop-frontend'), env, stdio: 'ignore' });
  while (!(await ready())) {
    if (child.exitCode !== null) throw new Error('native benchmark process exited before MCP startup');
    if (performance.now() - started > 15000) throw new Error('native MCP startup timeout');
    await sleep(20);
  }
  return { child, startupMs: performance.now() - started };
}
async function context() {
  const windowsResult = structured(await call('list_windows'));
  const windows = windowsResult.windows || windowsResult.windowHandles || [];
  const first = windows[0];
  const windowHandle = first.windowHandle || first.handle || first;
  const props = structured(await call('get_window_properties', { windowHandle }));
  return { windowHandle, root: props.rootElementHandle || props.root_element_handle || props.rootElement?.handle };
}
async function tree(ctx) { return structured(await call('get_element_tree', { elementHandle: ctx.root, maxElements: 1000 })); }
function elementHasId(element, id) { return (element.typeNamesAndIds || []).some((entry) => typeof entry === 'string' ? entry.endsWith('::' + id) : entry.id?.endsWith('::' + id)); }
async function qtyValue(elementHandle) { const props = structured(await call('get_element_properties', { elementHandle })); return Number(props.accessibleLabel || 0); }
function totalQty(t) { const element = (t.elements || []).find((e) => elementHasId(e, 'qty-value')); return Number(element?.accessibleLabel || 0); }
function countLines(t) { return (t.elements || []).filter((e) => e.accessibleLabel === 'Quantity').length; }
function countResults(t) { return (t.elements || []).filter((e) => e.accessibleRole === 'ListItem').length; }
async function find(ctx, predicate, description) { const found = (await tree(ctx)).elements?.find(predicate); if (!found?.handle) throw new Error('missing benchmark target ' + description); return found; }
async function waitFor(description, predicate, timeout = 1200) {
  const started = performance.now();
  while (performance.now() - started < timeout) { if (await predicate()) return performance.now() - started; await sleep(8); }
  throw new Error('benchmark observation timeout: ' + description);
}

async function main() {
  const startupRuns = [];
  for (const rows of [10000, 100000]) {
    const run = await start(rows);
    await sleep(500);
    startupRuns.push({ rows, coldStartupMs: run.startupMs, idleWorkingSetBytes: await memoryBytes(run.child.pid) });
    run.child.kill();
    await sleep(250);
  }

  const { child } = await start(10000);
  try {
    await sleep(500);
    const ctx = await context();
    const searchValues = ['retail', 'wholesale', 'Grocery', 'Beverage'];
    const searchLatencies = [];
    for (let index = 0; index < iterations; index++) {
      const input = await find(ctx, (e) => (e.typeNamesAndIds || []).some((x) => typeof x === 'string' ? x.endsWith('::item-search') : x.id?.endsWith('::item-search')), 'item search');
      const value = searchValues[index % searchValues.length];
      await call('click_element', { elementHandle: input.handle });
      const started = performance.now();
      await call('set_element_value', { elementHandle: input.handle, value });
      const latency = await waitFor('search results', async () => countResults(await tree(ctx)) > 0);
      searchLatencies.push(performance.now() - started || latency);
    }


    const qtyElement = (await tree(ctx)).elements?.find((e) => elementHasId(e, 'qty-value'));
    if (!qtyElement?.handle) throw new Error('missing total quantity measurement target');
    const fixtureBarcodes = JSON.parse(await fs.readFile(path.resolve('desktop-frontend/fixtures/smoke-items.json'), 'utf8')).map((row) => row.barcode).filter(Boolean);
    const scanLatencies = [];
    for (let index = 0; index < iterations; index++) {
      const input = await find(ctx, (e) => (e.typeNamesAndIds || []).some((x) => typeof x === 'string' ? x.endsWith('::item-search') : x.id?.endsWith('::item-search')), 'item search');
      const before = await qtyValue(qtyElement.handle);
      const barcode = fixtureBarcodes[index % fixtureBarcodes.length];
      await call('dispatch_key_event', { windowHandle: ctx.windowHandle, text: '\x1b', eventType: 'PressAndRelease' });
      await sleep(80);
      await call('click_element', { elementHandle: input.handle });
      await call('set_element_value', { elementHandle: input.handle, value: barcode });
      await sleep(30);
      const started = performance.now();
      await call('dispatch_key_event', { windowHandle: ctx.windowHandle, text: special.Enter, eventType: 'PressAndRelease' });
      try {
        await waitFor('scan line insertion', async () => await qtyValue(qtyElement.handle) > before);
      } catch (error) {
        const debugTree = await tree(ctx);
        const inputs = (debugTree.elements || []).filter((e) => e.accessibleRole === 'TextInput' || e.accessibleRole === 'Combobox').map((e) => ({ label: e.accessibleLabel, value: e.accessibleValue, focused: e.accessibleFocused, enabled: e.accessibleEnabled }));
        const texts = (debugTree.elements || []).filter((e) => e.accessibleRole === 'Text').map((e) => e.accessibleLabel).slice(-15);
        console.error('scan debug', JSON.stringify({ barcode, before, after: totalQty(debugTree), resultCount: countResults(debugTree), inputs, texts }));
        throw error;
      }
      scanLatencies.push(performance.now() - started);
    }



    const scanP50 = percentile(scanLatencies, 50), scanP95 = percentile(scanLatencies, 95);
    const searchP50 = percentile(searchLatencies, 50), searchP95 = percentile(searchLatencies, 95);
    const failures = [];
    if (scanP95 > maxP95Ms) failures.push(`scan p95 ${scanP95.toFixed(1)}ms exceeds ${maxP95Ms}ms`);
    if (searchP95 > maxP95Ms) failures.push(`search p95 ${searchP95.toFixed(1)}ms exceeds ${maxP95Ms}ms`);
    for (const run of startupRuns) {
      if (run.coldStartupMs > maxStartupMs) failures.push(`${run.rows} rows startup ${run.coldStartupMs.toFixed(1)}ms exceeds ${maxStartupMs}ms`);
      if (!run.idleWorkingSetBytes || run.idleWorkingSetBytes > maxIdleMemoryBytes) failures.push(`${run.rows} rows idle memory missing or exceeds ${maxIdleMemoryBytes}`);
    }
    const report = {
      schemaVersion: 1,
      generatedAt: new Date().toISOString(),
      scope: 'native-foundation-contract: startup, memory, scan input latency, and search input latency',
      executable: path.relative(process.cwd(), exe),
      passed: failures.length === 0,
      productionQualified: false,
      pendingProductionMeasurements: ['cross-process browser memory comparison', 'frame latency under large-list scrolling', 'allocation counts/rates', 'network byte totals', 'barcode scanner hardware latency', 'printer hardware latency', 'low-end Windows hardware validation'],
      thresholds: { maxP95Ms, maxStartupMs, maxIdleMemoryBytes },
      startupRuns,
      interactions: { iterations, scanMs: scanLatencies.map((v) => Number(v.toFixed(2))), searchMs: searchLatencies.map((v) => Number(v.toFixed(2))), scanP50Ms: scanP50, scanP95Ms: scanP95, searchP50Ms: searchP50, searchP95Ms: searchP95, harness: 'Slint MCP action-to-accessibility-observation wall clock; includes harness polling overhead' },
      failures,
    };
    await fs.mkdir(path.dirname(out), { recursive: true });
    await fs.writeFile(out, JSON.stringify(report, null, 2) + '\n');
    console.log(JSON.stringify({ passed: report.passed, scanP95Ms: scanP95, searchP95Ms: searchP95, out }));
    process.exitCode = report.passed ? 0 : 1;
  } finally { child.kill(); }
}
main().catch(async (error) => { console.error(error); process.exitCode = 2; });
