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
await page.goto('http://127.0.0.1:18087/app/flow-tool');
await page.waitForTimeout(4500);
const d = await page.evaluate(() => {
  const cols = [...document.querySelectorAll('.list-row-head .list-row-col')].filter((el) => el.getBoundingClientRect().width > 0).map((el) => {
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    return { cls: el.className.replace('list-row-col', '').trim().slice(0, 30), x: Math.round(r.x), w: Math.round(r.width), flex: cs.flex, minW: cs.minWidth };
  });
  const rows = [...document.querySelectorAll('.list-row-container .list-row')].slice(0, 2).map((row) =>
    [...row.querySelectorAll('.list-row-col')].filter((el) => el.getBoundingClientRect().width > 0).map((el) => Math.round(el.getBoundingClientRect().width))
  );
  const level = document.querySelector('.list-row-head .level-left, .list-row-head');
  return { cols, rows, headW: level ? Math.round(level.getBoundingClientRect().width) : 0 };
});
console.log(JSON.stringify(d, null, 1));
await browser.close();
