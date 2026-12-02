import { execFile } from 'node:child_process';
import fs from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';
import { authenticate, chromium, openCaptureRoute, serializeDeskReads, verifiedStorage } from './desk_session.mjs';
import { invoiceListLink, invoiceRowLink, matchingInvoice, nativeAction, nativeObservation, waitForRoute, webAction, webObservation } from './navigation.mjs';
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
  const observe = async () => {
    const [web, native] = await Promise.all([webObservation(page), nativeObservation(slint)]);
    return { web, native };
  };
  const initial = await observe();
  const document = await matchingInvoice(page);
  const steps = [];
  for (const input of config.actions) {
    const action = { ...input, document };
    const results = await Promise.allSettled([webAction(page, action), nativeAction(slint, action)]);
    const errors = results.flatMap((result, index) => result.status === 'rejected'
      ? [`${index === 0 ? 'Edge' : 'native'} could not perform ${action.op}`] : []);
    if (errors.length) return { initial, steps, error: errors.join(', ') };
    // Read UI state after asynchronous Desk routing settles without substituting expected state.
    await delay(400);
    steps.push(await observe());
  }
  return { initial, steps };
}

async function idle(config, slint, page, nativeSample, edgeSample) {
  await waitForRoute(() => nativeObservation(slint), home, 'native idle');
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
  await eventually(async () => (await slint.elements()).find(field), 'native Awesomebar search input');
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

async function perf(slint, page, nativeSample, edgeSample) {
  const document = await matchingInvoice(page);
  const native = {
    name: 'native', sample: nativeSample,
    observe: () => nativeObservation(slint), paint: () => slint.screenshot(),
    click: (element) => slint.click(element), input: () => nativeInput(slint),
    async target(opening) {
      const elements = await slint.elements();
      return requireElement(elements, opening ? 'matching invoice row' : 'Back to list', (element) =>
        opening ? element.accessibleRole === 'ListItem' && element.accessibleLabel === document
          : element.accessibleLabel === 'Back to list');
    },
  };
  const web = {
    name: 'Edge', sample: edgeSample,
    observe: () => webObservation(page), paint: () => page.screenshot({ timeout: 8000 }),
    click: (element) => element.click({ timeout: 8000 }), input: () => webInput(page),
    async target(opening) {
      const target = opening ? invoiceRowLink(page, document) : invoiceListLink(page)
        .or(page.getByRole('link', { name: 'Sales Invoice', exact: true })).first();
      await target.waitFor({ timeout: 8000 });
      return target;
    },
  };
  return { native: await performanceProbe(native, document), web: await performanceProbe(web, document) };
}

async function main() {
  const config = JSON.parse(await fs.readFile(process.argv[2], 'utf8'));
  const slint = await connectSlint(config.port);
  await exec(config.python, [counterScript, '--resize', String(config.pid), '1366', '768'], { timeout: 8000 });
  if (config.mode !== 'idle') {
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
    await openCaptureRoute(page, config.baseUrl, route);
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
    else if (config.mode === 'perf') result = await perf(slint, page, nativeSample, edgeSample);
    else throw new Error('unknown live probe mode');
    await fs.writeFile(config.output, JSON.stringify(result, null, 2) + '\n');
  } finally {
    await edge.close();
  }
}

main().catch((error) => { console.error(error.message.split('\n')[0]); process.exitCode = 1; });
