#!/usr/bin/env node
/* Web Desk oracle capture for the verification kernel. */
import fs from 'node:fs/promises';
import path from 'node:path';
import { assertDeskRendered, authenticate, chromium, deskRoute, openCaptureRoute, serializeDeskReads, setDeskTheme, verifiedStorage } from './desk_session.mjs';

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
const browserChannel = arg('browser', 'msedge');

async function main() {
  await fs.mkdir(path.dirname(outFile), { recursive: true });
  const screenshotPath = outFile.replace(/\.json$/i, '.png');
  const browser = await chromium.launch({ headless: true, channel: browserChannel });
  try {
    const context = await browser.newContext({
      storageState: verifiedStorage(baseUrl),
      viewport: { width, height },
      deviceScaleFactor: 1,
      locale: 'en-US',
      timezoneId: 'UTC',
      reducedMotion: 'reduce',
      colorScheme: theme === 'dark' ? 'dark' : 'light',
    });
    const page = await context.newPage();
    await authenticate(context, baseUrl);
    await serializeDeskReads(context, baseUrl);
    await openCaptureRoute(page, baseUrl, route);
    await setDeskTheme(page, theme);
    await assertDeskRendered(page);
    await page.screenshot({ path: screenshotPath, fullPage: false, animations: 'disabled' });
    await assertDeskRendered(page);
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
      route: await deskRoute(page),
      observed_path: current.pathname,
      width,
      height,
      theme,
      screenshot_path: screenshotPath,
      title: dom.title,
      breadcrumb: dom.breadcrumb,
      visible_text: dom.visibleText,
      values: dom.values,
      content_region: [0, 0, width, height],
    };
    await fs.writeFile(outFile, JSON.stringify(output, null, 2) + '\n');
  } finally {
    await browser.close();
  }
}
main().catch((error) => { console.error(error); process.exit(1); });
