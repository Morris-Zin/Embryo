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
await page.goto('http://127.0.0.1:18086/app/scheduled-job-log');
await page.waitForTimeout(4000);
const d = await page.evaluate(() => {
  const pill = document.querySelector('.list-row .pill, .list-row .indicator-pill, [class*=pill]');
  if (!pill) return 'no pill';
  const cs = getComputedStyle(pill);
  const r = pill.getBoundingClientRect();
  const inner = pill.querySelector('span') || pill;
  const ics = getComputedStyle(inner);
  return {
    cls: pill.className, x: Math.round(r.x), w: Math.round(r.width), h: Math.round(r.height),
    bg: cs.backgroundColor, color: ics.color, borderColor: cs.borderColor,
    fontSize: ics.fontSize, fontWeight: ics.fontWeight, borderRadius: cs.borderRadius,
    padding: cs.padding,
  };
});
console.log(JSON.stringify(d));
await browser.close();
