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
  const out = [];
  document.querySelectorAll('input, select, .awesomplete, [class*=filter]').forEach((el) => {
    const r = el.getBoundingClientRect();
    if (r.y >= 50 && r.y < 160 && r.height >= 18 && r.width > 30) {
      out.push({ tag: el.tagName, cls: (el.className || '').toString().slice(0, 45), ph: el.placeholder || '', y: Math.round(r.y), h: Math.round(r.height), x: Math.round(r.x), w: Math.round(r.width) });
    }
  });
  return out.slice(0, 20);
});
console.log(JSON.stringify(d, null, 0));
await browser.close();
