import { createRequire } from 'node:module';
const require = createRequire(new URL('../../perf-suite/browser/package.json', import.meta.url));
const { chromium } = require('@playwright/test');
const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1180, height: 760 } });
await page.goto('http://127.0.0.1:18086/login');
await page.fill('#login_email', 'Administrator');
await page.fill('#login_password', process.env.ADMIN_PASSWORD);
await page.click('.btn-login, button[type="submit"]');
await page.waitForTimeout(2500);
await page.goto('http://127.0.0.1:18086/app/scheduled-job-log');
await page.waitForTimeout(4500);
await page.screenshot({ path: '/tmp/sjl-oracle-fresh.png' });
const d = await page.evaluate(() => {
  // measure truncation: find first row first-column cell, compare scrollWidth vs clientWidth positions
  const row = document.querySelector('.list-row-container .list-row, .list-row');
  if (!row) return 'no row';
  const cells = [...row.querySelectorAll('[class*=col]')].filter((el) => el.getBoundingClientRect().width > 30);
  return cells.slice(0, 3).map((el) => {
    const r = el.getBoundingClientRect();
    const inner = el.querySelector('a,span') || el;
    const ir = inner.getBoundingClientRect();
    return { x: Math.round(r.x), w: Math.round(r.width), textX: Math.round(ir.x), textW: Math.round(ir.width), text: el.textContent.trim().slice(0, 40) };
  });
});
console.log(JSON.stringify(d));
await browser.close();
