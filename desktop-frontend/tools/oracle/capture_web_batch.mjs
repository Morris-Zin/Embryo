#!/usr/bin/env node
/* Batch web-vs-web oracle capture used for SSIM noise-floor calibration. */
import fs from 'node:fs/promises';
import path from 'node:path';
import { authenticate, chromium, openCaptureRoute, setDeskTheme } from './desk_session.mjs';

function arg(name, fallback = '') {
  const index = process.argv.indexOf(`--${name}`);
  return index >= 0 ? process.argv[index + 1] : fallback;
}
const configPath = path.resolve(arg('config'));

function safeName(value) {
  return value.replace(/[^A-Za-z0-9_.-]+/g, '_').replace(/^_+|_+$/g, '') || 'route';
}
async function capturePage(page, baseUrl, item, screenshotPath) {
  await openCaptureRoute(page, baseUrl, item.captureUrl);
  await setDeskTheme(page, item.theme);
  await page.screenshot({ path: screenshotPath, fullPage: false, animations: 'disabled' });
  return {
    screenshotPath,
  };
}

async function main() {
  const config = JSON.parse(await fs.readFile(configPath, 'utf8'));
  const baseUrl = String(config.baseUrl || 'http://127.0.0.1:18086').replace(/\/$/, '');
  const browserChannel = config.browser || process.env.KHITMEE_VERIFY_WEB_BROWSER || 'msedge';
  const profileRoot = path.resolve(config.profileDir);
  const results = [];
  await fs.mkdir(profileRoot, { recursive: true });
  const groups = new Map();
  for (const item of config.cases) {
    const key = `${item.width}x${item.height}:${item.theme || 'light'}`;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(item);
  }
  for (const [groupKey, items] of groups) {
    const first = items[0];
    const context = await chromium.launchPersistentContext(path.join(profileRoot, safeName(groupKey)), {
      headless: true,
      channel: browserChannel === 'chromium' ? undefined : browserChannel,
      viewport: { width: Number(first.width), height: Number(first.height) },
      deviceScaleFactor: 1,
      locale: 'en-US',
      timezoneId: 'UTC',
      reducedMotion: 'reduce',
      colorScheme: first.theme === 'dark' ? 'dark' : 'light',
    });
    try {
      await authenticate(context, baseUrl);
      const page = context.pages[0] || await context.newPage();
      for (const item of items) {
        const captures = {};
        for (const label of ['a', 'b']) {
          const directory = path.resolve(item.outDir);
          await fs.mkdir(directory, { recursive: true });
          const screenshotPath = path.join(directory, `${label}.png`);
          captures[label] = await capturePage(page, baseUrl, item, screenshotPath);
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
  const out = path.resolve(config.out);
  await fs.mkdir(path.dirname(out), { recursive: true });
  await fs.writeFile(out, JSON.stringify({ schemaVersion: 1, browser: browserChannel, results }, null, 2) + '\n');
}
main().catch((error) => { console.error(error); process.exit(1); });
