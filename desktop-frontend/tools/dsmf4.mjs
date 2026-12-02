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
  const sf = document.querySelector('.standard-filter-section');
  if (!sf) return 'no section';
  const out = { sectionH: Math.round(sf.getBoundingClientRect().height), children: [] };
  [...sf.children].forEach((c) => {
    const r = c.getBoundingClientRect();
    out.children.push({ cls: (c.className || '').toString().slice(0, 40), y: Math.round(r.y), h: Math.round(r.height), x: Math.round(r.x), w: Math.round(r.width), text: (c.textContent || '').trim().slice(0, 25) });
  });
  return out;
});
console.log(JSON.stringify(d, null, 1));
await browser.close();
