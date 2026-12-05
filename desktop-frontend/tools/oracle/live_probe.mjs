import { execFile, spawn } from 'node:child_process';
import { once } from 'node:events';
import path from 'node:path';
import fs from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';
import { assertDeskRendered, authenticate, connectEdge, deskRoute, dismissIdleHomeDialog, openCaptureRoute, openDesk, serializeDeskReads, verifiedStorage } from './desk_session.mjs';
import { invoiceListLink, invoiceRowLink, isShellSearch, matchingInvoices, nativeAction, nativeObservation, openNativeHome, webAction, webObservation } from './navigation.mjs';
import { connectSlint, eventually, listRowDocument, requireElement } from './slint_session.mjs';
import { installWebRouteTiming, nativeRouteTiming, readNativeTrace, webRouteTiming } from '../perf/route_timing.mjs';
import { a11yProbe, settingsProbe } from './settings_a11y_probe.mjs';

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
  }, `${side} navigation observation`, 25000);
  const [web, native] = await Promise.all([read(readWeb, 'Edge'), read(readNative, 'native')]);
  const initial = { web, native };
  const [document] = (await matchingInvoices(page, slint)).keys();
  const steps = [];
  for (const input of config.actions) {
    const action = { ...input, document };
    const previous = steps.at(-1) || initial;
    const routesChange = action.op !== 'key' || action.key === 'ctrl+b';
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
  await assertDeskRendered(page);
  const renderedFrames = async () => (await readNativeTrace(config.nativeTrace))
    .filter((entry) => entry.event === 'frame_presented').length;
  const beforeFrames = await renderedFrames();
  page.on('request', onRequest);
  const before = await Promise.all([nativeSample(), edgeSample()]);
  await delay(config.seconds * 1000);
  const after = await Promise.all([nativeSample(), edgeSample()]);
  const afterFrames = await renderedFrames();
  page.off('request', onRequest);
  await assertDeskRendered(page);
  const afterImage = await slint.screenshot();
  return {
    seconds: Math.min(after[0].time - before[0].time, after[1].time - before[1].time) >= config.seconds ? config.seconds : null,
    native_sample_window: [before[0].time, after[0].time],
    native_frame_counts: [beforeFrames, afterFrames],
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
    timings.push(await timedRoute(probe, element, opening ? routeB : routeA));
  }
  return timings;
}

async function timedRoute(probe, element, route, open = probe.click) {
  await probe.timing.arm(route);
  await open(element);
  return probe.timing.ready(route);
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
    metrics.input_samples = await probe.input();
    metrics.input_latency_p95_ms = p95(metrics.input_samples);
  } catch (error) {
    metrics.input_error = error.message.split('\n')[0];
  }
  return metrics;
}

async function measureJourneys(probe, document) {
  const form = `${list}/${encodeURIComponent(document)}`;
  // Warm both views before measuring the repeat journeys in the same process.
  for (const [opening, route] of [[true, form], [false, list]]) {
    await timedRoute(probe, await probe.target(opening, document), route);
  }
  const start = await probe.sample();
  const first = await journey(probe, list, form, document);
  const firstEnd = await probe.sample();
  const second = await journey(probe, list, form, document);
  const secondEnd = await probe.sample();
  const samples = [...first, ...second];
  return {
    route_change_ms: p95(samples.map(({ paint }) => paint)),
    journey_data_visible_ms: p95(samples.map(({ data }) => data)),
    route_samples: samples,
    journey_cpu_seconds: cpuDelta(start, firstEnd),
    journey_memory_bytes: total(firstEnd, 'private_bytes'),
    repeat_memory_bytes: total(secondEnd, 'private_bytes'),
  };
}

async function clientCenter(slint, element) {
  const { absolutePosition, size } = await slint.elementProperties(element);
  const scale = slint.properties.scaleFactor;
  return [
    Math.round((absolutePosition.x + size.width / 2) * scale),
    Math.round((absolutePosition.y + size.height / 2) * scale),
  ];
}

async function nativeJourneyTargets(slint, probe, document) {
  await probe.prepareList();
  const row = await probe.target(true, document);
  const open = await clientCenter(slint, row);
  await timedRoute(probe, row, `${list}/${encodeURIComponent(document)}`);
  const back = await probe.target(false);
  const close = await clientCenter(slint, back);
  await timedRoute(probe, back, list);
  return { document, open, close };
}

async function nativeJourneys(config) {
  await eventually(async () => (await readNativeTrace(config.nativeTrace))
    .some((entry) => entry.event === 'data_frame' && entry.route === list), 'native journey list data frame', 30000);
  await exec(config.python, [counterScript, '--resize', String(config.pid), '1366', '768'], { timeout: 8000 });
  const { document, open, close } = config.targets;
  return measureJourneys({
    timing: nativeRouteTiming(config.nativeTrace),
    target: (opening) => opening ? open : close,
    click: (position) => exec(config.python, [counterScript, '--click', String(config.pid), ...position.map(String)], { timeout: 8000 }),
    sample: () => counters(config.python, ['--tree', config.pid]),
  }, document);
}

async function nativeInput(config, slint) {
  await slint.click(requireElement(await slint.elements(), 'shell search', isShellSearch));
  const input = await eventually(() => slint.find('Awesomebar search', 'TextInput'), 'native Awesomebar search input');
  await slint.click(input);
  const values = [];
  try {
    for (const character of 'inv2026') {
      const offset = (await readNativeTrace(config.nativeTrace)).length;
      await exec(config.python, [counterScript, '--key', String(config.pid), character], { timeout: 8000 });
      const elapsed = await eventually(async () => {
        const events = (await readNativeTrace(config.nativeTrace)).slice(offset);
        const key = events.find((entry) => entry.event === 'key_pressed' && entry.glyph === character);
        const frame = events.find((entry) => entry.event === 'input_frame' && entry.glyph === character);
        return key && frame ? { ms: frame.ms - key.ms } : null;
      }, 'native Awesomebar glyph frame');
      values.push(elapsed.ms);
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
    for (const character of 'inv2026') {
      await field.evaluate((element) => {
        window.khitmeeInputTiming = new Promise((resolve) => {
          element.addEventListener('keydown', () => {
            const start = performance.now();
            element.addEventListener('input', () => {
              requestAnimationFrame(() => requestAnimationFrame(() => resolve(performance.now() - start)));
            }, { once: true });
          }, { once: true });
        });
      });
      await page.keyboard.press(character);
      if (!(await field.inputValue()).endsWith(character)) throw new Error('Edge Awesomebar did not receive the key');
      values.push(await page.evaluate(() => window.khitmeeInputTiming));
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
  const profile = await fs.mkdtemp(path.join(path.dirname(config.output), 'cold-profile-'));
  const trace = config.output.replace(/\.json$/, '.trace.jsonl');
  await fs.rm(trace, { force: true });
  const env = {
    ...process.env,
    KHITMEE_ALLOW_MULTIPLE_INSTANCES: '1',
    KHITMEE_PERF_TRACE: trace,
    KHITMEE_ERP_URL: config.baseUrl,
    APPDATA: profile,
    KHITMEE_NATIVE_DATA_DIR: path.join(profile, 'data'),
    KHITMEE_STATE_DIR: profile,
  };
  delete env.KHITMEE_VERIFY_EDGE_STORAGE;
  delete env.KHITMEE_VERIFY_SID;
  delete env.SLINT_MCP_PORT;
  delete env.SLINT_EMIT_DEBUG_INFO;
  delete env.KHITMEE_INITIAL_SCREEN;
  delete env.KHITMEE_ERP_WAREHOUSE;
  const child = spawn(config.nativeExe, ['/app/home'], { env, stdio: 'ignore', cwd: fileURLToPath(new URL('../../', import.meta.url)) });
  const exited = once(child, 'exit');
  // Retain cleanup ownership even if starting the child fails.
  exited.catch(() => {});
  try {
    return await eventually(async () => {
      const events = await readNativeTrace(trace);
      if (child.exitCode != null || child.signalCode != null) throw new Error('native cold startup exited early');
      const frame = events.find((entry) => entry.event === 'first_presented');
      const ready = events.find((entry) => entry.event === 'shell_ready');
      const shell = events.find((entry) => entry.event === 'shell_frame');
      if (frame) result.first_frame_ms = frame.ms;
      if (ready) result.shell_ready_ms = ready.ms;
      if (shell) result.first_paint_ms = shell.ms;
      const applied = events.find((entry) => entry.event === 'data_applied' && entry.route === home);
      if (applied) result.home_data_applied_ms = applied.ms;
      const layout = events.find((entry) => entry.event === 'home_layout_frame' && entry.route === home);
      if (layout) result.home_layout_visible_ms = layout.ms;
      const data = events.find((entry) => entry.event === 'data_frame' && entry.route === home);
      return shell && data ? { data_visible_ms: data.ms } : null;
    }, 'native cold Home data frame', 30000);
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
    await context.addInitScript(installWebRouteTiming);
    const page = await context.newPage();
    const started = performance.now();
    try {
      await openCaptureRoute(page, baseUrl, home);
      await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
      return { data_visible_ms: performance.now() - started };
    } finally {
      result.first_paint_ms = await page.evaluate(() =>
        window.khitmeeRouteTiming.entries.paint.find((entry) => entry.name === 'first-contentful-paint')?.startTime
          ?? performance.getEntriesByName('first-contentful-paint')[0]?.startTime
          ?? null).catch(() => null);
    }
  } finally {
    await context.close();
  }
}

async function uncachedJourneys(probe, documents) {
  const timings = [];
  for (const document of documents) {
    const target = await probe.target(true, document);
    const measurement = await timedRoute(probe, target, `${list}/${encodeURIComponent(document)}`,
      (element) => probe.openUncached(element, document));
    timings.push(measurement.data);
    await timedRoute(probe, await probe.target(false), list);
  }
  return { network_data_visible_ms: p95(timings), uncached_samples: timings };
}

async function perf(config, slint, page, edge, nativeSample, edgeSample) {
  const invoiceLabels = await matchingInvoices(page, slint);
  const [document, ...otherInvoices] = invoiceLabels.keys();
  const native = {
    name: 'native', sample: nativeSample,
    timing: nativeRouteTiming(config.nativeTrace),
    click: (element) => slint.click(element), openUncached: (element) => slint.click(element), input: () => nativeInput(config, slint),
    async prepareList() {
      const back = await slint.find('Back to list', 'Button');
      if (back) {
        await timedRoute(native, back, list);
      }
    },
    target(opening, name = document) {
      return eventually(async () => {
        if (!opening) return slint.find('Back to list', 'Button');
        const label = invoiceLabels.get(name);
        const row = label && await slint.find(label, 'Button');
        if (row && listRowDocument(await slint.elementProperties(row)) === name) return row;
        // Invoice titles can repeat. Resolve those by the exact document name.
        return (await slint.elements()).find((element) => listRowDocument(element) === name);
      }, opening ? 'native matching invoice row' : 'native Back to list', 8000);
    },
  };
  const web = {
    name: 'Edge', sample: edgeSample,
    timing: webRouteTiming(page),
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
  const documents = otherInvoices.slice(0, 5);
  if (documents.length !== 5) {
    result.native.network_error = result.web.network_error = 'five distinct invoices must appear in both lists';
  } else {
    await collectMetrics(result.native, 'network', () => uncachedJourneys(native, documents));
    await collectMetrics(result.web, 'network', () => uncachedJourneys(web, documents));
  }
  result.native_uncached_documents = result.native.uncached_samples ? documents : [];
  try {
    result.native_repeat_targets = await nativeJourneyTargets(slint, native, document);
  } catch (error) {
    result.native.journey_error = error.message.split('\n')[0];
  }
  await collectMetrics(result.native, 'input', async () => {
    const samples = await native.input();
    return { input_samples: samples, input_latency_p95_ms: p95(samples) };
  });
  Object.assign(result.web, await performanceProbe(web, document));
  // A failed cold Home can leave widget requests running on the bench after
  // its Edge context closes. Keep this separate from the route journeys.
  await collectMetrics(result.web, 'startup', () => coldWeb(edge, config.baseUrl, result.web));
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
  if (config.mode === 'native-repeat') {
    const result = {};
    await collectMetrics(result, 'journey', () => nativeJourneys(config));
    await fs.writeFile(config.output, JSON.stringify(result, null, 2) + '\n');
    return;
  }
  const slint = await connectSlint(config.port, { minimumWidth: 1024 });
  await exec(config.python, [counterScript, '--resize', String(config.pid), '1366', '768'], { timeout: 8000 });
  if (config.mode === 'idle') {
    await eventually(async () => (await readNativeTrace(config.nativeTrace))
      .some((entry) => entry.route === home && entry.event === 'data_frame'), 'native Home data frame', 30000);
    await openNativeHome(slint);
  }
  else {
    // Start the Edge reference once the owned native window has booted so the
    // native login and Edge's first request do not compete for the Desk pool.
    await eventually(async () => {
      const elements = await slint.elements();
      return elements.some(isShellSearch) && elements.some(listRowDocument);
    }, 'native Desk shell and Sales Invoice rows', config.mode === 'navigation' ? 30000 : 15000);
  }
  const edge = config.edgePort
    ? await eventually(() => connectEdge(config.edgePort).catch(() => null), 'dedicated Edge CDP endpoint', 10000)
    : await connectEdge(undefined, process.env.KHITMEE_VERIFY_WEB_BROWSER);
  let context;
  let page;
  try {
    context = await edge.newContext({ viewport: { width: 1366, height: 768 }, storageState: verifiedStorage(config.baseUrl) });
    await authenticate(context, config.baseUrl);
    await serializeDeskReads(context, config.baseUrl);
    if (config.mode === 'perf') await context.addInitScript(installWebRouteTiming);
    page = await context.newPage();
    if (config.mode === 'idle') await openDesk(page, config.baseUrl, home);
    else if (config.mode !== 'settings') await openCaptureRoute(page, config.baseUrl, list);
    if (config.mode === 'perf' || config.mode === 'idle') {
      // The untimed setup respects the bench's Desk pool admission limit.
      // Observe and time the application with its own request behavior.
      await context.unrouteAll({ behavior: 'wait' });
    }
    const idleReference = config.mode === 'idle' ? await dismissIdleHomeDialog(page) : {};
    const cdp = config.edgeJob ? null : await edge.newBrowserCDPSession();
    const nativeSample = () => counters(config.python, ['--tree', config.pid]);
    const edgeSample = async () => {
      if (config.edgeJob) return counters(config.python, ['--job', config.edgeJob]);
      const result = await cdp.send('SystemInfo.getProcessInfo');
      return counters(config.python, ['--pids', ...result.processInfo.map((item) => item.id)]);
    };
    let result;
    if (config.mode === 'idle') result = await idle(config, slint, page, nativeSample, edgeSample);
    else if (config.mode === 'navigation') result = await navigation(config, slint, page);
    else if (config.mode === 'perf') result = await perf(config, slint, page, edge, nativeSample, edgeSample);
    else if (config.mode === 'settings') result = await settingsProbe(config, slint, page);
    else if (config.mode === 'a11y') result = await a11yProbe(config, slint, page);
    else throw new Error('unknown live probe mode');
    if (config.mode === 'idle') Object.assign(result.web, idleReference);
    await fs.writeFile(config.output, JSON.stringify(result, null, 2) + '\n');
  } catch (error) {
    await page?.screenshot({ path: config.output.replace(/\.json$/, '.error.png'), timeout: 3000 }).catch(() => {});
    throw error;
  } finally {
    try { await context?.close(); } finally { await edge.close(); }
  }
}

main().catch((error) => { console.error(error.message.split('\n')[0]); process.exitCode = 1; });
