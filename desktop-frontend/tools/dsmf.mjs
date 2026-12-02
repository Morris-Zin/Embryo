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
  const fa = document.querySelector('.filter-section');
  const head = document.querySelector('.list-row-head');
  const controls = [];
  if (fa) fa.querySelectorAll('.filter-field, .form-group, .input-with-feedback, select, input, .checkbox').forEach((el) => {
    const r = el.getBoundingClientRect();
    if (r.width > 5 && r.height > 5) controls.push({ cls: el.className.slice(0, 32), y: Math.round(r.y), h: Math.round(r.height), w: Math.round(r.width), x: Math.round(r.x) });
  });
  return {
    faY: fa ? Math.round(fa.getBoundingClientRect().y) : 0,
    faH: fa ? Math.round(fa.getBoundingClientRect().height) : 0,
    headY: head ? Math.round(head.getBoundingClientRect().y) : 0,
    controls: controls.slice(0, 10),
  };
});
console.log(JSON.stringify(d, null, 1));
await browser.close();
