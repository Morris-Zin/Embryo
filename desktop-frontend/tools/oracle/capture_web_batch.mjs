#!/usr/bin/env node
/* Batch web-vs-web oracle capture used for SSIM noise-floor calibration. */
import fs from 'node:fs/promises';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { authenticate, chromium, openCaptureRoute, serializeDeskReads, setDeskTheme } from './desk_session.mjs';

function arg(name, fallback = '') {
  const index = process.argv.indexOf(`--${name}`);
  return index >= 0 ? process.argv[index + 1] : fallback;
}
const configPath = path.resolve(arg('config'));

async function capturePage(page, baseUrl, item, screenshotPath) {
  await openCaptureRoute(page, baseUrl, item.captureUrl);
  await setDeskTheme(page, item.theme);
  await page.screenshot({ path: screenshotPath, fullPage: false, animations: 'disabled' });
  return {
    screenshotPath,
  };
}

async function captureSample(context, baseUrl, item, label, screenshotPath) {
  for (let attempt = 0; ; attempt += 1) {
    const page = await context.newPage();
    try {
      return await capturePage(page, baseUrl, item, screenshotPath);
    } catch (error) {
      const lines = error.message.split('\n');
      const transient = error.name === 'TimeoutError' || lines[0].includes('HTTP 429');
      if (attempt >= 1 || !transient) {
        const detail = lines.find((line) => line.includes('waiting for locator'));
        throw new Error(`${item.key} ${item.width}x${item.height} ${item.theme} (${label}): ${lines[0]}${detail ? ` ${detail.trim()}` : ''}`);
      }
    } finally {
      await page.close();
    }
    await delay(1000);
  }
}

async function main() {
  const config = JSON.parse(await fs.readFile(configPath, 'utf8'));
  const baseUrl = String(config.baseUrl || 'http://127.0.0.1:18086').replace(/\/$/, '');
  const browserChannel = config.browser || process.env.KHITMEE_VERIFY_WEB_BROWSER || 'msedge';
  const results = [];
  const groups = new Map();
  for (const item of config.cases) {
    const key = `${item.width}x${item.height}:${item.theme || 'light'}`;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(item);
  }
  const browser = await chromium.launch({ headless: true, channel: browserChannel });
  try {
    for (const items of groups.values()) {
      const first = items[0];
      const context = await browser.newContext({
        viewport: { width: Number(first.width), height: Number(first.height) },
        deviceScaleFactor: 1,
        locale: 'en-US',
        timezoneId: 'UTC',
        reducedMotion: 'reduce',
        colorScheme: first.theme === 'dark' ? 'dark' : 'light',
      });
      try {
        await authenticate(context, baseUrl);
        await serializeDeskReads(context, baseUrl);
        for (const item of items) {
          const captures = {};
          for (const label of ['a', 'b']) {
            const directory = path.resolve(item.outDir);
            await fs.mkdir(directory, { recursive: true });
            const screenshotPath = path.join(directory, `${label}.png`);
            captures[label] = await captureSample(context, baseUrl, item, label, screenshotPath);
          }
          results.push({
            key: item.key,
            route: item.route,
            captureUrl: item.captureUrl || item.route,
            width: Number(item.width),
            height: Number(item.height),
            theme: item.theme || 'light',
            captures,
          });
        }
      } finally {
        await context.close();
      }
    }
  } finally {
    await browser.close();
  }
  const out = path.resolve(config.out);
  await fs.mkdir(path.dirname(out), { recursive: true });
  await fs.writeFile(out, JSON.stringify({ schemaVersion: 1, browser: browserChannel, results }, null, 2) + '\n');
}
main().catch((error) => { console.error(error.message.split('\n')[0]); process.exitCode = 1; });
