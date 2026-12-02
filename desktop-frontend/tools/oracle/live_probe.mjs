import { execFile, spawn } from 'node:child_process';
import { once } from 'node:events';
import path from 'node:path';
import fs from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';
import { authenticate, chromium, deskRoute, openCaptureRoute, openIdleHome, serializeDeskReads, verifiedStorage } from './desk_session.mjs';
import { invoiceListLink, invoiceRowLink, matchingInvoices, nativeAction, nativeObservation, openNativeHome, waitForRoute, webAction, webObservation } from './navigation.mjs';
import { connectSlint, eventually, requireElement } from './slint_session.mjs';

const exec = promisify(execFile);
const counterScript = fileURLToPath(new URL('../perf/process_evidence.py', import.meta.url));
const list = '/app/sales-invoice';
const home = '/app/home';

async function counters(python, args) {
  const { stdout } = await exec(python, [counterScript, ...args.map(String)], { timeout: 8000 });
  return JSON.parse(stdout);
}

function total(sample, key) {
  return Object.values(sample.processes).reduce((sum, process) => sum + process[key], 0);
}

function cpuDelta(before, after) {
  if (Object.keys(before.processes).sort().join() !== Object.keys(after.processes).sort().join()) {
    throw new Error('process membership changed during the measurement');
  }
  const delta = total(after, 'cpu_seconds') - total(before, 'cpu_seconds');
  if (delta < 0) throw new Error('process CPU counter moved backwards');
  return delta;
}

const p95 = (values) => [...values].sort((a, b) => a - b)[Math.ceil(values.length * 0.95) - 1];

async function navigation(config, slint, page) {
  const readWeb = () => webObservation(page);
  const readNative = () => nativeObservation(slint);
  const read = (observe, side, previous) => eventually(async () => {
    try {
      const state = await observe();
      return state.route !== previous ? state : null;
    } catch {
      return null;
    }
  }, `${side} navigation observation`, 12000);
  const [web, native] = await Promise.all([read(readWeb, 'Edge'), read(readNative, 'native')]);
  const initial = { web, native };
  const [document] = await matchingInvoices(page, slint);
  const steps = [];
  for (const input of config.actions) {
    const action = { ...input, document };
    const previous = steps.at(-1) || initial;
    const routesChange = action.op !== 'key';
    const next = {};
    // The bench admits one Desk request at a time. Wait for each client's
    // observed transition before asking the other client to fetch its page.
    for (const [key, label, perform, observe] of [
      ['native', 'native', () => nativeAction(slint, action), readNative],
      ['web', 'Edge', () => webAction(page, action), readWeb],
    ]) {
      try {
        await perform();
        next[key] = await read(observe, label, routesChange ? previous[key].route : undefined);
      } catch (error) {
        return { initial, steps, error: `${label} ${action.op}: ${error.message.split('\n')[0]}` };
      }
    }
    steps.push(next);
  }
  return { initial, steps };
}

async function idle(config, slint, page, nativeSample, edgeSample) {
  const requests = [];
  const onRequest = (request) => requests.push(new URL(request.url()).pathname);
  const beforeImage = await slint.screenshot();
  await delay(1600);
  page.on('request', onRequest);
  const before = await Promise.all([nativeSample(), edgeSample()]);
  await delay(config.seconds * 1000);
  const after = await Promise.all([nativeSample(), edgeSample()]);
  page.off('request', onRequest);
  await delay(1200); // Let Slint publish its final one-second render sample.
  const afterImage = await slint.screenshot();
  return {
    seconds: Math.min(after[0].time - before[0].time, after[1].time - before[1].time) >= config.seconds ? config.seconds : null,
    native_sample_window: [before[0].time, after[0].time],
    native: {
      cpu_percent: 100 * cpuDelta(before[0], after[0]) / (after[0].time - before[0].time),
      memory_bytes: total(after[0], 'private_bytes'),
      endpoint_frames_differ: !beforeImage.equals(afterImage),
    },
    web: {
      cpu_percent: 100 * cpuDelta(before[1], after[1]) / (after[1].time - before[1].time),
      memory_bytes: total(after[1], 'private_bytes'),
      network_requests: [...new Set(requests)].sort(),
    },
  };
}

async function journey(probe, routeA, routeB, document) {
  const timings = [];
  for (let index = 0; index < 20; index += 1) {
    const opening = index % 2 === 0;
    const element = await probe.target(opening, document);
    const started = performance.now();
    await probe.click(element);
    await waitForRoute(probe.observe, opening ? routeB : routeA, probe.name);
    await probe.paint();
    timings.push(performance.now() - started);
  }
  return timings;
}

async function performanceProbe(probe, document) {
  const metrics = {};
  try {
    await probe.prepareList();
    Object.assign(metrics, await measureJourneys(probe, document));
  } catch (error) {
    metrics.journey_error = error.message.split('\n')[0];
  }
  try {
    metrics.input_latency_p95_ms = p95(await probe.input());
  } catch (error) {
    metrics.input_error = error.message.split('\n')[0];
  }
  return metrics;
}

async function measureJourneys(probe, document) {
  const form = `${list}/${encodeURIComponent(document)}`;
  // Warm both views before measuring the repeat journeys in the same process.
  for (const [opening, route] of [[true, form], [false, list]]) {
    await probe.click(await probe.target(opening, document));
    await waitForRoute(probe.observe, route, probe.name);
    await probe.paint();
  }
  const start = await probe.sample();
  const first = await journey(probe, list, form, document);
  const firstEnd = await probe.sample();
  const second = await journey(probe, list, form, document);
  const secondEnd = await probe.sample();
  return {
    route_change_ms: p95([...first, ...second]),
    journey_cpu_seconds: cpuDelta(start, firstEnd),
    journey_memory_bytes: total(firstEnd, 'private_bytes'),
    repeat_memory_bytes: total(secondEnd, 'private_bytes'),
  };
}

async function nativeInput(slint) {
  const field = (element) => element.accessibleRole === 'TextInput' && element.accessibleLabel === 'Awesomebar search';
  await slint.click(requireElement(await slint.elements(), 'shell search', (element) => element.accessibleLabel === 'Search or jump to'));
  const input = await eventually(async () => (await slint.elements()).find(field), 'native Awesomebar search input');
  await slint.click(input);
  const values = [];
  try {
    for (const character of 'INV2026') {
      const before = await slint.screenshot();
      const start = performance.now();
      await slint.key(character);
      await eventually(async () => (await slint.elements()).some((element) => field(element) &&
        String(element.accessibleValue || '').endsWith(character)), 'native Awesomebar glyph');
      if (before.equals(await slint.screenshot())) throw new Error('native glyph produced no changed frame');
      values.push(performance.now() - start);
    }
  } finally {
    await slint.key('\x1b');
  }
  return values;
}

async function webInput(page) {
  await page.keyboard.press('Control+k');
  const field = page.locator('#navbar-search:visible').first();
  await field.click({ timeout: 8000 });
  const values = [];
  try {
    for (const character of 'INV2026') {
      const before = await field.screenshot({ timeout: 8000 });
      const start = performance.now();
      await page.keyboard.press(character);
      if (!(await field.inputValue()).endsWith(character)) throw new Error('Edge Awesomebar did not receive the key');
      if (before.equals(await field.screenshot({ timeout: 8000 }))) throw new Error('Edge glyph produced no changed frame');
      values.push(performance.now() - start);
    }
  } finally {
    await field.fill('');
  }
  return values;
}

async function collectMetrics(result, label, measure) {
  try {
    Object.assign(result, await measure());
  } catch (error) {
    result[`${label}_error`] = error.message.split('\n')[0];
  }
}

async function coldNative(config, result) {
  const profile = path.join(path.dirname(config.output), 'cold-profile');
  const env = {
    ...process.env,
    SLINT_MCP_PORT: String(config.startupPort),
    SLINT_EMIT_DEBUG_INFO: '1',
    KHITMEE_INITIAL_SCREEN: 'workspace',
    KHITMEE_ERP_URL: config.baseUrl,
    APPDATA: profile,
    KHITMEE_NATIVE_DATA_DIR: path.join(profile, 'data'),
  };
  delete env.KHITMEE_VERIFY_EDGE_STORAGE;
  delete env.KHITMEE_VERIFY_SID;
  const started = performance.now();
  const child = spawn(config.nativeExe, { env, stdio: 'ignore', cwd: fileURLToPath(new URL('../../', import.meta.url)) });
  const exited = once(child, 'exit');
  // Retain cleanup ownership even if starting the child fails.
  exited.catch(() => {});
  try {
    const slint = await connectSlint(config.startupPort, { minimumWidth: 1024 });
    await eventually(async () => (await slint.elements()).some((element) =>
      element.accessibleLabel === 'Search or jump to'), 'native cold Desk shell', 18000);
    await slint.screenshot();
    result.first_paint_ms = performance.now() - started;
    await openNativeHome(slint);
    await slint.screenshot();
    return { data_visible_ms: performance.now() - started };
  } finally {
    if (child.exitCode == null && child.signalCode == null) child.kill();
    await exited.catch(() => {});
  }
}

async function coldWeb(edge, baseUrl, result) {
  const context = await edge.newContext({
    viewport: { width: 1366, height: 768 }, storageState: verifiedStorage(baseUrl),
  });
  try {
    await authenticate(context, baseUrl);
    const page = await context.newPage();
    const started = performance.now();
    try {
      await openCaptureRoute(page, baseUrl, home);
      await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
      return { data_visible_ms: performance.now() - started };
    } finally {
      result.first_paint_ms = await page.evaluate(() =>
        performance.getEntriesByName('first-contentful-paint')[0]?.startTime ?? null).catch(() => null);
    }
  } finally {
    await context.close();
  }
}

async function uncachedJourneys(probe, documents) {
  const timings = [];
  for (const document of documents) {
    const target = await probe.target(true, document);
    const started = performance.now();
    await probe.openUncached(target, document);
    await waitForRoute(probe.observe, `${list}/${encodeURIComponent(document)}`, probe.name);
    await probe.paint();
    timings.push(performance.now() - started);
    await probe.click(await probe.target(false));
    await waitForRoute(probe.observe, list, probe.name);
  }
  return { network_data_visible_ms: p95(timings), uncached_samples: timings };
}

async function perf(config, slint, page, edge, nativeSample, edgeSample) {
  const [document, ...otherInvoices] = await matchingInvoices(page, slint);
  const native = {
    name: 'native', sample: nativeSample,
    observe: () => nativeObservation(slint), paint: () => slint.screenshot(),
    click: (element) => slint.click(element), openUncached: (element) => slint.click(element), input: () => nativeInput(slint),
    async prepareList() {
      if ((await nativeObservation(slint).catch(() => null))?.selected) {
        await nativeAction(slint, { op: 'breadcrumb' });
      }
      await waitForRoute(native.observe, list, native.name);
    },
    target(opening, name = document) {
      return eventually(async () => (await slint.elements()).find((element) =>
        opening ? element.accessibleRole === 'ListItem' && element.accessibleLabel === name
          : element.accessibleLabel === 'Back to list'),
      opening ? 'native matching invoice row' : 'native Back to list', 8000);
    },
  };
  const web = {
    name: 'Edge', sample: edgeSample,
    observe: () => webObservation(page), paint: () => page.screenshot({ timeout: 8000 }),
    click: (element) => element.click({ timeout: 8000 }),
    async openUncached(element, document) {
      const [response] = await Promise.all([
        page.waitForResponse((response) => {
          const request = response.request();
          const url = new URL(response.url());
          return url.pathname.endsWith('/frappe.desk.form.load.getdoc') &&
            (new URLSearchParams(request.postData() || url.search).get('name') === document);
        }, { timeout: 15000 }),
        element.click({ timeout: 8000 }),
      ]);
      if (!response.ok() || (await response.json()).exc) throw new Error('Edge uncached document request failed');
    },
    input: () => webInput(page),
    async prepareList() {
      if (await deskRoute(page).catch(() => null) !== list) await openCaptureRoute(page, config.baseUrl, list);
    },
    async target(opening, name = document) {
      const target = opening ? invoiceRowLink(page, name) : invoiceListLink(page)
        .or(page.getByRole('link', { name: 'Sales Invoice', exact: true })).first();
      await target.waitFor({ timeout: 8000 });
      return target;
    },
  };
  const result = { native: {}, web: {} };
  await collectMetrics(result.web, 'startup', () => coldWeb(edge, config.baseUrl, result.web));
  const documents = otherInvoices.slice(0, 5);
  if (documents.length !== 5) {
    result.native.network_error = result.web.network_error = 'five distinct invoices must appear in both lists';
  } else {
    await collectMetrics(result.native, 'network', () => uncachedJourneys(native, documents));
    await collectMetrics(result.web, 'network', () => uncachedJourneys(web, documents));
  }
  result.native_uncached_documents = result.native.uncached_samples ? documents : [];
  Object.assign(result.native, await performanceProbe(native, document));
  Object.assign(result.web, await performanceProbe(web, document));
  return result;
}

async function main() {
  const config = JSON.parse(await fs.readFile(process.argv[2], 'utf8'));
  if (config.mode === 'cold-native') {
    const result = {};
    await collectMetrics(result, 'startup', () => coldNative(config, result));
    await fs.writeFile(config.output, JSON.stringify(result, null, 2) + '\n');
    return;
  }
  const slint = await connectSlint(config.port);
  await exec(config.python, [counterScript, '--resize', String(config.pid), '1366', '768'], { timeout: 8000 });
  if (config.mode === 'idle') await openNativeHome(slint);
  else {
    // Start the Edge reference once the owned native window has booted so the
    // native login and Edge's first request do not compete for the Desk pool.
    await eventually(async () => {
      const elements = await slint.elements();
      return elements.some((element) => element.accessibleRole === 'Button' &&
        element.accessibleLabel === 'Search or jump to') &&
        elements.some((element) => element.accessibleRole === 'ListItem' && element.accessibleLabel?.trim());
    }, 'native Desk shell and Sales Invoice rows', 15000);
  }
  const edge = await chromium.launch({ channel: process.env.KHITMEE_VERIFY_WEB_BROWSER || 'msedge', headless: true });
  try {
    const context = await edge.newContext({ viewport: { width: 1366, height: 768 }, storageState: verifiedStorage(config.baseUrl) });
    await authenticate(context, config.baseUrl);
    await serializeDeskReads(context, config.baseUrl);
    const page = await context.newPage();
    const route = config.mode === 'idle' ? home : list;
    const idleReference = config.mode === 'idle' ? await openIdleHome(page, config.baseUrl) : {};
    if (config.mode !== 'idle') await openCaptureRoute(page, config.baseUrl, route);
    if (config.mode === 'perf' || config.mode === 'idle') {
      // The untimed setup respects the bench's Desk pool admission limit.
      // Observe and time the application with its own request behavior.
      await context.unrouteAll({ behavior: 'wait' });
    }
    const cdp = await edge.newBrowserCDPSession();
    const nativeSample = () => counters(config.python, ['--tree', config.pid]);
    const edgeSample = async () => {
      const result = await cdp.send('SystemInfo.getProcessInfo');
      return counters(config.python, ['--pids', ...result.processInfo.map((item) => item.id)]);
    };
    let result;
    if (config.mode === 'idle') result = await idle(config, slint, page, nativeSample, edgeSample);
    else if (config.mode === 'navigation') result = await navigation(config, slint, page);
    else if (config.mode === 'perf') result = await perf(config, slint, page, edge, nativeSample, edgeSample);
    else throw new Error('unknown live probe mode');
    if (config.mode === 'idle') Object.assign(result.web, idleReference);
    await fs.writeFile(config.output, JSON.stringify(result, null, 2) + '\n');
  } finally {
    await edge.close();
  }
}

main().catch((error) => { console.error(error.message.split('\n')[0]); process.exitCode = 1; });
