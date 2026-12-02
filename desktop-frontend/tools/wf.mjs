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
for (const route of ['web-template', 'kanban-board']) {
  await page.goto('http://127.0.0.1:18087/app/' + route);
  await page.waitForTimeout(4500);
  const d = await page.evaluate(() => {
    const fa = document.querySelector('.filter-section, .list-filter');
    const out = { area: null, controls: [] };
    if (fa) {
      const cs = getComputedStyle(fa);
      out.area = { padding: cs.padding, margin: cs.margin, h: fa.getBoundingClientRect().height };
      fa.querySelectorAll('.filter-field, .filter-button, input, .checkbox').forEach((el) => {
        const r = el.getBoundingClientRect();
        if (r.width) out.controls.push({ cls: el.className.slice(0, 40), h: Math.round(r.height), y: Math.round(r.y) });
      });
    }
    // column widths
    const cols = [...document.querySelectorAll('.list-row-head .list-row-col')].map((el) => {
      const r = el.getBoundingClientRect();
      return { cls: el.className.replace('list-row-col', '').trim().slice(0, 30), x: Math.round(r.x), w: Math.round(r.width) };
    });
    out.cols = cols;
    return out;
  });
  console.log(route, JSON.stringify(d, null, 1).slice(0, 1500));
}
await browser.close();
