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
const d = await page.evaluate(() => {
  // find the header row cells and first data row cells
  const headerCells = [...document.querySelectorAll('.list-row-head .list-row-col, [class*=head] [class*=col]')]
    .map((el) => { const r = el.getBoundingClientRect(); return r.width > 5 ? { x: Math.round(r.x), w: Math.round(r.width), t: el.textContent.trim().slice(0, 18) } : null; })
    .filter(Boolean);
  const firstRow = document.querySelector('.list-row-container .list-row, .list-row');
  const rowCells = firstRow ? [...firstRow.querySelectorAll('[class*=col]')]
    .map((el) => { const r = el.getBoundingClientRect(); return r.width > 5 ? { x: Math.round(r.x), w: Math.round(r.width), t: el.textContent.trim().slice(0, 18) } : null; })
    .filter(Boolean).slice(0, 8) : [];
  return { headerCells: headerCells.slice(0, 8), rowCells };
});
console.log(JSON.stringify(d));
await browser.close();
