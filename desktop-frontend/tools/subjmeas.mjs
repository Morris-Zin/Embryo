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
await page.goto('http://127.0.0.1:18087/app/stock-entry-type');
await page.waitForTimeout(4000);
const d = await page.evaluate(() => {
  const row = document.querySelector('.list-row');
  if (!row) return 'no row';
  const subj = row.querySelector('.level-item a, .list-subject a, a');
  const cs = getComputedStyle(subj);
  const pill = row.querySelector('.indicator-pill, .pill');
  return { subjText: subj.textContent.trim().slice(0,20), color: cs.color, weight: cs.fontWeight, size: cs.fontSize, family: cs.fontFamily.slice(0,40),
    pillBg: pill ? getComputedStyle(pill).backgroundColor : null, pillColor: pill ? getComputedStyle(pill).color : null };
});
console.log(JSON.stringify(d));
await browser.close();
