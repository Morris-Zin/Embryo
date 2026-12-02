#!/usr/bin/env node
/* Web Desk oracle capture for the verification kernel. */
import { createRequire } from 'node:module';
import fs from 'node:fs/promises';
import path from 'node:path';
import { existsSync } from 'node:fs';
import { execFileSync } from 'node:child_process';

const require = createRequire(new URL('../../../perf-suite/browser/package.json', import.meta.url));
const { chromium } = require('@playwright/test');
function arg(name, fallback = '') {
  const index = process.argv.indexOf(`--${name}`);
  return index >= 0 ? process.argv[index + 1] : fallback;
}
const baseUrl = arg('base-url', 'http://127.0.0.1:18086').replace(/\/$/, '');
const route = arg('route', '/app');
const width = Number(arg('width', '1180'));
const height = Number(arg('height', '760'));
const theme = arg('theme', 'light');
const outFile = path.resolve(arg('out'));
const username = arg(
  'username',
  process.env.KHITMEE_ERP_USER || process.env.ERPNEXT_USERNAME || process.env.KHITMEE_ERP_USERNAME || 'Administrator',
);
const password = process.env.KHITMEE_ERP_PASS || process.env.ERPNEXT_PASSWORD || process.env.ADMIN_PASSWORD || process.env.KHITMEE_ERP_PASSWORD || '';
const browserChannel = arg('browser', process.env.KHITMEE_VERIFY_WEB_BROWSER || 'msedge');

async function browserProcessInfo(port) {
  const version = await fetch(`http://127.0.0.1:${port}/json/version`).then((response) => response.json());
  return await new Promise((resolve, reject) => {
    const ws = new WebSocket(version.webSocketDebuggerUrl);
    const timer = setTimeout(() => reject(new Error('browser process-info websocket timed out')), 3000);
    ws.onopen = () => ws.send(JSON.stringify({ id: 1, method: 'SystemInfo.getProcessInfo' }));
    ws.onerror = () => { clearTimeout(timer); reject(new Error('browser process-info websocket failed')); };
    ws.onmessage = (event) => {
      clearTimeout(timer);
      ws.close();
      const message = JSON.parse(String(event.data));
      resolve(message.result.processInfo || []);
    };
  });
}
function processMemoryBytes(pids) {
  if (process.platform !== 'win32') return null;
  let total = 0;
  for (const pid of pids) {
    try {
      const line = execFileSync('tasklist', ['/FI', `PID eq ${pid}`, '/FO', 'CSV', '/NH'], { encoding: 'utf8' }).trim().split(/\r?\n/)[0];
      const columns = line.match(/"([^"]*)"/g)?.map((value) => value.slice(1, -1)) || [];
      const memory = columns[4]?.replace(/[^0-9]/g, '');
      if (memory) total += Number(memory) * 1024;
    } catch {}
  }
  return total || null;
}

async function validateSession(context) {
  const response = await context.request.get(`${baseUrl}/api/method/frappe.auth.get_logged_user`, { timeout: 10000 });
  if (!response.ok()) return false;
  const body = await response.json().catch(() => ({}));
  return Boolean(body.message && body.message !== 'Guest');
}

async function loginWithApi(context) {
  const cachedSid = process.env.KHITMEE_VERIFY_SID || '';
  if (cachedSid) {
    await context.addCookies([{ name: 'sid', value: cachedSid, url: baseUrl }]);
    if (await validateSession(context)) return;
    throw new Error('cached web oracle session was rejected');
  }
  if (!password) {
    throw new Error('web oracle credentials are missing (KHITMEE_ERP_USER/KHITMEE_ERP_PASS)');
  }
  const response = await context.request.post(`${baseUrl}/api/method/login`, {
    form: { usr: username, pwd: password },
    timeout: 10000,
  });
  if (!response.ok()) {
    throw new Error(`web oracle login failed with HTTP ${response.status()}`);
  }
  const cookies = await context.cookies(baseUrl);
  if (!cookies.some((cookie) => cookie.name === 'sid' && cookie.value)) {
    throw new Error('web oracle login did not establish a sid cookie');
  }
}

async function main() {
  await fs.mkdir(path.dirname(outFile), { recursive: true });
  const screenshotPath = outFile.replace(/\.json$/i, '.png');
  const launchOptions = { headless: true };
  if (browserChannel === 'chromium') {
    const devinChrome = 'C:/devin/chrome/chrome-win64/chrome.exe';
    if (process.platform === 'win32' && existsSync(devinChrome)) launchOptions.executablePath = devinChrome;
  } else {
    launchOptions.channel = browserChannel;
  }
  const debugPort = 24000 + Math.floor(Math.random() * 20000);
  launchOptions.args = [`--remote-debugging-port=${debugPort}`];
  const browser = await chromium.launch(launchOptions);
  const context = await browser.newContext({
    viewport: { width, height },
    deviceScaleFactor: 1,
    locale: 'en-US',
    timezoneId: 'UTC',
    reducedMotion: 'reduce',
    colorScheme: theme === 'dark' ? 'dark' : 'light',
  });
  const page = await context.newPage();
  const requests = [];
  page.on('requestfinished', (request) => requests.push({ url: request.url(), resourceType: request.resourceType() }));
  await loginWithApi(context);
  const started = Date.now();
  await page.goto('about:blank');
  await page.goto(`${baseUrl}${route}`, { waitUntil: 'domcontentloaded' });
  const domContentMs = Date.now() - started;
  await page.waitForLoadState('networkidle', { timeout: 10000 }).catch(() => {});
  let processStart = [];
  try { processStart = await browserProcessInfo(debugPort); } catch {}
  const cpuStarted = Date.now();
  await page.waitForTimeout(700);
  let processEnd = [];
  try { processEnd = await browserProcessInfo(debugPort); } catch {}
  const dataVisibleMs = Date.now() - started;
  await page.screenshot({ path: screenshotPath, fullPage: false, animations: 'disabled' });
  const dom = await page.evaluate(() => {
    const clean = (value) => String(value || '').replace(/\s+/g, ' ').trim();
    const breadcrumb = [...document.querySelectorAll('.breadcrumb a, .breadcrumb li, .breadcrumb-item')]
      .map((element) => clean(element.innerText)).filter(Boolean);
    const listValues = [...document.querySelectorAll('.list-row .list-row-col, .list-row-container .list-row-col')]
      .map((element) => clean(element.innerText)).filter(Boolean);
    const reportValues = [...document.querySelectorAll('.report-wrapper td, .datatable td')]
      .map((element) => clean(element.innerText)).filter(Boolean);
    const controlValues = [...document.querySelectorAll('.form-control, input, select, textarea')]
      .filter((element) => {
        const rect = element.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0;
      })
      .map((element) => clean(element.value || element.selectedOptions?.[0]?.textContent || element.getAttribute('placeholder')))
      .filter(Boolean);
    const labels = [...document.querySelectorAll('.form-column .control-label, label.control-label')]
      .map((element) => clean(element.innerText)).filter(Boolean);
    const values = [...new Set([...listValues, ...reportValues, ...labels, ...controlValues])].slice(0, 120);
    const visibleText = clean(document.body.innerText).split(/ (?=[A-Z0-9])/).filter(Boolean).slice(0, 120);
    return {
      title: document.title || clean(document.querySelector('h1')?.innerText),
      breadcrumb,
      values,
      visibleText,
    };
  });
  const current = new URL(page.url());
  const startCpu = processStart.reduce((total, item) => total + Number(item.cpuTime || 0), 0);
  const endCpu = processEnd.reduce((total, item) => total + Number(item.cpuTime || 0), 0);
  const cpuElapsed = Math.max(0.001, (Date.now() - cpuStarted) / 1000);
  const browserPids = [...new Set(processEnd.map((item) => Number(item.id)).filter(Boolean))];
  const output = {
    route: current.pathname + current.hash,
    width,
    height,
    theme,
    screenshot_path: screenshotPath,
    title: dom.title,
    breadcrumb: dom.breadcrumb,
    visible_text: dom.visibleText,
    values: dom.values,
    timings: {
      first_paint_ms: domContentMs,
      data_visible_ms: dataVisibleMs,
    },
    memory_bytes: processMemoryBytes(browserPids),
    cpu_percent: processEnd.length ? Math.max(0, ((endCpu - startCpu) / cpuElapsed) * 100) : null,
    process_count: browserPids.length,
    content_region: [0, 0, width, height],
    network_request_count: requests.length,
  };
  await fs.writeFile(outFile, JSON.stringify(output, null, 2) + '\n');
  await browser.close();
}
main().catch((error) => { console.error(error); process.exit(1); });
