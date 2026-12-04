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
  const cols = [...document.querySelectorAll('.list-row-head .list-row-col')].filter((el) => el.getBoundingClientRect().width > 0).map((el) => {
    const r = el.getBoundingClientRect();
    return { x: Math.round(r.x), w: Math.round(r.width) };
  });
  const level = document.querySelector('.list-row-head .level-left');
  const rail = document.querySelector('.list-row-head .level-right, .list-row-head .list-row-col:last-child');
  return { cols, levelW: level ? Math.round(level.getBoundingClientRect().width) : 0, levelX: level ? Math.round(level.getBoundingClientRect().x) : 0 };
});
console.log(JSON.stringify(d));
await browser.close();
