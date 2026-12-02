import { createRequire } from 'node:module';
const require = createRequire(new URL('../../perf-suite/browser/package.json', import.meta.url));
const { chromium } = require('@playwright/test');
const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1180, height: 760 } });
await page.goto('http://127.0.0.1:18087/login');
await page.fill('#login_email', 'Administrator');
await page.fill('#login_password', process.env.ADMIN_PASSWORD);
await page.click('.btn-login, button[type="submit"]');
await page.waitForTimeout(2500);
await page.goto('http://127.0.0.1:18087/app/doctype-settings-map');
await page.waitForTimeout(4500);
const d = await page.evaluate(() => {
  const fa = document.querySelector('.filter-section');
  const rows = [];
  const walk = (el, depth) => {
    const r = el.getBoundingClientRect();
    if (depth <= 4 && r.height >= 18 && r.height <= 50 && r.width > 30 && r.y < 160 && r.y >= 50) {
      rows.push({ tag: el.tagName, cls: (el.className || '').toString().slice(0, 42), y: Math.round(r.y), h: Math.round(r.height), x: Math.round(r.x), w: Math.round(r.width) });
    }
    if (depth < 6) [...el.children].forEach((c) => walk(c, depth + 1));
  };
  if (fa) walk(fa, 0);
  // dedupe nested
  const seen = new Set();
  return rows.filter((r) => { const k = r.y + '|' + r.h + '|' + r.x; if (seen.has(k)) return false; seen.add(k); return true; }).slice(0, 25);
});
console.log(JSON.stringify(d));
await browser.close();
