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
await page.goto('http://127.0.0.1:18087/app/stock-entry-type');
await page.waitForTimeout(4000);
const d = await page.evaluate(() => {
  const row = document.querySelector('.list-row');
  if (!row) return 'no row';
  const out = {};
  const rail = [...row.querySelectorAll('.level-right span, .list-row-activity span')].find((el) => el.textContent.trim());
  if (rail) { const cs = getComputedStyle(rail); out.rail = { text: rail.textContent.trim(), color: cs.color, weight: cs.fontWeight, size: cs.fontSize }; }
  const pill = row.querySelector('.pill, .indicator-pill');
  if (pill) { const cs = getComputedStyle(pill); out.pill = { text: pill.textContent.trim().slice(0,15), color: cs.color, weight: cs.fontWeight, bg: cs.backgroundColor, size: cs.fontSize }; }
  const head = document.querySelector('.list-row-head .list-row-col, .list-row-head span');
  if (head) { const cs = getComputedStyle(head); out.header = { color: cs.color, weight: cs.fontWeight, size: cs.fontSize }; }
  return out;
});
console.log(JSON.stringify(d));
await browser.close();
