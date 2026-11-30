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
  const sf = document.querySelector('.standard-filter-section');
  if (!sf) return 'no section';
  return [...sf.children].map((c) => {
    const r = c.getBoundingClientRect();
    const inner = c.querySelector('input, select, .checkbox, label');
    const ir = inner ? inner.getBoundingClientRect() : null;
    return {
      wrapY: Math.round(r.y), wrapH: Math.round(r.height), x: Math.round(r.x),
      inner: ir ? { tag: inner.tagName, y: Math.round(ir.y), h: Math.round(ir.height) } : null,
    };
  });
});
console.log(JSON.stringify(d));
await browser.close();
