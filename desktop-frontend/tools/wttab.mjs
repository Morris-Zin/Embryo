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
await page.goto('http://127.0.0.1:18087/app/website-theme/Standard');
await page.waitForTimeout(4500);
await page.click('text=Stylesheet');
await page.waitForTimeout(1500);
const d = await page.evaluate(() => {
  const out = [];
  document.querySelectorAll('.form-page .frappe-control').forEach((el) => {
    const r = el.getBoundingClientRect();
    const label = el.querySelector('.control-label')?.textContent?.trim();
    if (label && r.height > 0) out.push({ label, y: Math.round(r.y), h: Math.round(r.height) });
  });
  return out.slice(0, 10);
});
console.log(JSON.stringify(d));
await page.screenshot({ path: '/tmp/wt-oracle-stylesheet.png' });
await browser.close();
