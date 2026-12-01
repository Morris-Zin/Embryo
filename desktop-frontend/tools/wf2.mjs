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
for (const route of ['customer', 'supplier', 'item', 'sales-order']) {
  await page.goto('http://127.0.0.1:18086/app/' + route);
  await page.waitForTimeout(4500);
  const d = await page.evaluate(() => {
    const fa = document.querySelector('.filter-section');
    const items = [];
    if (fa) {
      const walk = (el) => {
        const r = el.getBoundingClientRect();
        if (r.height >= 20 && r.height <= 45 && r.width > 40 && r.width < 300 && el.children.length <= 6) {
          items.push({ tag: el.tagName, cls: el.className.slice(0, 45), y: Math.round(r.y), h: Math.round(r.height) });
        }
        [...el.children].forEach(walk);
      };
      [...fa.children].forEach(walk);
    }
    return { areaH: fa ? Math.round(fa.getBoundingClientRect().height) : 0, items: items.slice(0, 14) };
  });
  console.log(route, JSON.stringify(d));
}
await browser.close();
