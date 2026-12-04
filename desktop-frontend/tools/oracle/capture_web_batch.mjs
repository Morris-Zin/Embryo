#!/usr/bin/env node
/* Batch web-vs-web oracle capture used for SSIM noise-floor calibration. */
import fs from 'node:fs/promises';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { assertDeskRendered, authenticate, chromium, openCaptureRoute, serializeDeskReads, setDeskTheme, verifiedStorage } from './desk_session.mjs';

function arg(name, fallback = '') {
  const index = process.argv.indexOf(`--${name}`);
  return index >= 0 ? process.argv[index + 1] : fallback;
}
const configPath = path.resolve(arg('config'));

async function captureRoute(context, baseUrl, items) {
  for (let attempt = 0; ; attempt += 1) {
    const page = await context.newPage();
    let item = items[0];
    try {
      await openCaptureRoute(page, baseUrl, item.captureUrl);
      const results = [];
      for (const next of items) {
        item = next;
        const { width, height, theme } = item;
        await page.setViewportSize({ width, height });
        await page.emulateMedia({ colorScheme: theme });
        await setDeskTheme(page, theme);
        const directory = path.resolve(item.outDir);
        await fs.mkdir(directory, { recursive: true });
        const captures = {};
        for (const label of ['a', 'b']) {
          const screenshotPath = path.join(directory, `${label}.png`);
          await assertDeskRendered(page);
          await page.screenshot({ path: screenshotPath, fullPage: false, animations: 'disabled' });
          await assertDeskRendered(page);
          captures[label] = { screenshotPath };
          if (label === 'a') await delay(500);
        }
        results.push({ key: item.key, route: item.route, width, height, theme, captures });
      }
      return results;
    } catch (error) {
      const lines = error.message.split('\n');
      const transient = error.name === 'TimeoutError' || lines[0].includes('HTTP 429');
      if (attempt >= 1 || !transient) {
        const detail = lines.find((line) => line.includes('waiting for locator'));
        throw new Error(`${item.key} ${item.width}x${item.height} ${item.theme}: ${lines[0]}${detail ? ` ${detail.trim()}` : ''}`);
      }
    } finally {
      await page.close();
    }
    await delay(1000);
  }
}

async function main() {
  const config = JSON.parse(await fs.readFile(configPath, 'utf8'));
  const baseUrl = String(config.baseUrl || 'http://127.0.0.1:18087').replace(/\/$/, '');
  const browserChannel = config.browser || process.env.KHITMEE_VERIFY_WEB_BROWSER || 'msedge';
  const results = [];
  const unavailable = {};
  const groups = new Map();
  for (const item of config.cases) {
    const key = item.captureUrl;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(item);
  }
  const browser = await chromium.launch({ headless: true, channel: browserChannel });
  try {
    const context = await browser.newContext({
      storageState: verifiedStorage(baseUrl),
      viewport: { width: 1366, height: 768 },
      deviceScaleFactor: 1,
      locale: 'en-US',
      timezoneId: 'UTC',
      reducedMotion: 'reduce',
      colorScheme: 'light',
    });
    await authenticate(context, baseUrl);
    await serializeDeskReads(context, baseUrl);
    for (const items of groups.values()) {
      try {
        results.push(...await captureRoute(context, baseUrl, items));
      } catch (error) {
        unavailable[items[0].key] = error.message;
      }
    }
  } finally {
    await browser.close();
  }
  const out = path.resolve(config.out);
  await fs.mkdir(path.dirname(out), { recursive: true });
  await fs.writeFile(out, JSON.stringify({ schemaVersion: 1, browser: browserChannel, results, unavailable }, null, 2) + '\n');
}
main().catch((error) => { console.error(error.message.split('\n')[0]); process.exitCode = 1; });
