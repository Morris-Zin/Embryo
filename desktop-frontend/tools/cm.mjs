import { createRequire } from 'node:module';
const require = createRequire(new URL('../../perf-suite/browser/package.json', import.meta.url));
const { chromium } = require('@playwright/test');
const pw = process.env.ADMIN_PASSWORD;
const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1180, height: 760 } });
await page.goto('http://127.0.0.1:18087/login');
await page.fill('#login_email', 'Administrator');
await page.fill('#login_password', pw);
await page.click('.btn-login, button[type="submit"]');
await page.waitForTimeout(2500);
await page.goto('http://127.0.0.1:18087/app/stock-ledger-entry');
await page.waitForTimeout(5000);
const data = await page.evaluate(() => {
  const cols = [...document.querySelectorAll('.list-row-head .list-header-subject, .list-row-head .list-row-col')].map(el => {
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    return { cls: el.className.slice(0,60), x: Math.round(r.x*10)/10, w: Math.round(r.width*10)/10, flex: cs.flex, minW: cs.minWidth, text: el.textContent.trim().slice(0,20), align: cs.textAlign };
  });
  const row1 = [...document.querySelectorAll('.list-row-container .list-row:first-of-type .list-row-col, .list-rows .list-row:first-of-type .list-row-col')].map(el => {
    const r = el.getBoundingClientRect();
    return { x: Math.round(r.x*10)/10, w: Math.round(r.width*10)/10, text: el.textContent.trim().slice(0,24), align: getComputedStyle(el).textAlign };
  });
  const head = document.querySelector('.list-row-head');
  const hr = head ? head.getBoundingClientRect() : null;
  const scroller = document.querySelector('.list-rows, .frappe-list');
  return { cols, row1, headX: hr && Math.round(hr.x), headW: hr && Math.round(hr.width), scrollW: head ? head.scrollWidth : 0, clientW: head ? head.clientWidth : 0 };
});
console.log(JSON.stringify(data, null, 1));
await browser.close();
