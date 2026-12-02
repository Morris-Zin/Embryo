#!/usr/bin/env node
/* Batch web-vs-web oracle capture used for SSIM noise-floor calibration. */
import { createRequire } from 'node:module';
import fs from 'node:fs/promises';
import path from 'node:path';

const require = createRequire(new URL('../../../perf-suite/browser/package.json', import.meta.url));
const { chromium } = require('@playwright/test');
function arg(name, fallback = '') {
  const index = process.argv.indexOf(`--${name}`);
  return index >= 0 ? process.argv[index + 1] : fallback;
}
const configPath = path.resolve(arg('config'));
const username = process.env.KHITMEE_ERP_USER || process.env.ERPNEXT_USERNAME || process.env.KHITMEE_ERP_USERNAME || 'Administrator';
const password = process.env.KHITMEE_ERP_PASS || process.env.ERPNEXT_PASSWORD || process.env.ADMIN_PASSWORD || process.env.KHITMEE_ERP_PASSWORD || '';

function safeName(value) {
  return value.replace(/[^A-Za-z0-9_.-]+/g, '_').replace(/^_+|_+$/g, '') || 'route';
}
async function validateSession(context, baseUrl) {
  const response = await context.request.get(`${baseUrl}/api/method/frappe.auth.get_logged_user`, { timeout: 10000 });
  if (!response.ok()) return false;
  const body = await response.json().catch(() => ({}));
  return Boolean(body.message && body.message !== 'Guest');
}
async function authenticate(context, baseUrl) {
  const cachedSid = process.env.KHITMEE_VERIFY_SID || '';
  if (cachedSid) {
    await context.addCookies([{ name: 'sid', value: cachedSid, url: baseUrl }]);
    if (await validateSession(context, baseUrl)) return;
  }
  if (!password) throw new Error('web oracle credentials are missing');
  const response = await context.request.post(`${baseUrl}/api/method/login`, {
    form: { usr: username, pwd: password },
    timeout: 10000,
  });
  if (!response.ok()) throw new Error(`web oracle login failed with HTTP ${response.status()}`);
  if (!(await validateSession(context, baseUrl))) throw new Error('web oracle login did not establish a user session');
}

async function capturePage(page, baseUrl, captureUrl, screenshotPath, settleMs) {
  const started = Date.now();
  const response = await page.goto(`${baseUrl}${captureUrl}`, { waitUntil: 'domcontentloaded', timeout: 20000 });
  await page.waitForLoadState('networkidle', { timeout: 12000 }).catch(() => {});
  await page.waitForTimeout(settleMs);
  await page.screenshot({ path: screenshotPath, fullPage: false, animations: 'disabled' });
  return {
    finalUrl: page.url(),
    status: response ? response.status() : null,
    title: await page.title(),
    elapsedMs: Date.now() - started,
    screenshotPath,
  };
}

async function main() {
  const config = JSON.parse(await fs.readFile(configPath, 'utf8'));
  const baseUrl = String(config.baseUrl || 'http://127.0.0.1:18086').replace(/\/$/, '');
  const browserChannel = config.browser || process.env.KHITMEE_VERIFY_WEB_BROWSER || 'msedge';
  const settleMs = Number(config.settleMs || 700);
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
          captures[label] = await capturePage(page, baseUrl, item.captureUrl || item.route, screenshotPath, settleMs);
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
