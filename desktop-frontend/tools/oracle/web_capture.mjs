#!/usr/bin/env node
/* Web Desk oracle capture for the verification kernel. */
import { createRequire } from 'node:module';
import fs from 'node:fs/promises';
import path from 'node:path';
import { existsSync } from 'node:fs';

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
const username = arg('username', process.env.ERPNEXT_USERNAME || process.env.KHITMEE_ERP_USERNAME || 'Administrator');
const password = process.env.ERPNEXT_PASSWORD || process.env.ADMIN_PASSWORD || process.env.KHITMEE_ERP_PASSWORD || '';

async function main() {
  await fs.mkdir(path.dirname(outFile), { recursive: true });
  const screenshotPath = outFile.replace(/\.json$/i, '.png');
  const launchOptions = { headless: true };
  const devinChrome = 'C:/devin/chrome/chrome-win64/chrome.exe';
  if (process.platform === 'win32' && existsSync(devinChrome)) launchOptions.executablePath = devinChrome;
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
  if (password) {
    await page.goto(`${baseUrl}/login`, { waitUntil: 'domcontentloaded' });
    await page.fill('#login_email', username);
    await page.fill('#login_password', password);
    await Promise.all([
      page.waitForLoadState('networkidle').catch(() => {}),
      page.click('.btn-login, button[type="submit"]'),
    ]);
  }
  const started = Date.now();
  await page.goto('about:blank');
  await page.goto(`${baseUrl}${route}`, { waitUntil: 'domcontentloaded' });
  const domContentMs = Date.now() - started;
  await page.waitForLoadState('networkidle', { timeout: 10000 }).catch(() => {});
  await page.waitForTimeout(700);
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
    memory_bytes: null,
    cpu_percent: null,
    process_count: 0,
    content_region: [0, 0, width, height],
    network_request_count: requests.length,
  };
  await fs.writeFile(outFile, JSON.stringify(output, null, 2) + '\n');
  await browser.close();
}
main().catch((error) => { console.error(error); process.exit(1); });
