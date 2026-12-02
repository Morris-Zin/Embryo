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
for (const route of ['customer', 'sales-order']) {
  await page.goto('http://127.0.0.1:18087/app/' + route);
  await page.waitForTimeout(4500);
  const d = await page.evaluate(() => {
    const sf = document.querySelector('.standard-filter-section');
    if (!sf) return 'no section';
    const kids = [...sf.children].map((c) => {
      const r = c.getBoundingClientRect();
      return { y: Math.round(r.y), h: Math.round(r.height), x: Math.round(r.x), w: Math.round(r.width) };
    });
    return { sectionW: Math.round(sf.getBoundingClientRect().width), sectionX: Math.round(sf.getBoundingClientRect().x), kids };
  });
  console.log(route, JSON.stringify(d));
}
await browser.close();
