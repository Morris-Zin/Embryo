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
    const q = (sel) => { const el = document.querySelector(sel); if (!el) return null; const r = el.getBoundingClientRect(); return { y: Math.round(r.y), h: Math.round(r.height) }; };
    return {
      filterArea: q('.filter-section, .list-filter, .filter-list'),
      head: q('.list-row-head'),
      chips: [...document.querySelectorAll('.filter-button, .filter-tag, .awesomplete')].length,
      sortSelector: q('.sort-selector'),
      listFilters: q('.list-filters'),
      pageHead: q('.page-head'),
    };
  });
  console.log(route, JSON.stringify(d));
}
await browser.close();
