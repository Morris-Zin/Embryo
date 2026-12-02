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
await page.goto('http://127.0.0.1:18086/app/doctype-settings-map');
await page.waitForTimeout(4500);
const d = await page.evaluate(() => {
  const row = document.querySelector('.list-row-container .list-row');
  if (!row) return null;
  const cs = getComputedStyle(row);
  const head = document.querySelector('.list-row-head');
  const hcs = head ? getComputedStyle(head) : null;
  const cell = row.querySelector('.list-row-col');
  const ccs = cell ? getComputedStyle(cell) : null;
  return {
    rowBorder: cs.borderBottom, rowBg: cs.backgroundColor,
    headBorder: hcs ? hcs.borderBottom : null, headBg: hcs ? hcs.backgroundColor : null,
    cellBorder: ccs ? ccs.borderRight : null,
  };
});
console.log(JSON.stringify(d));
await browser.close();
