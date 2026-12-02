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
await page.goto('http://127.0.0.1:18087/app/scheduled-job-log');
await page.waitForTimeout(4000);
const d = await page.evaluate(() => {
  const pills = [...document.querySelectorAll('[class*=pill]')].filter((el) => {
    const r = el.getBoundingClientRect();
    return r.width > 20 && r.height > 10 && el.textContent.trim() === 'Complete';
  });
  return pills.slice(0, 1).map((pill) => {
    const cs = getComputedStyle(pill);
    const r = pill.getBoundingClientRect();
    return {
      cls: pill.className, x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height),
      bg: cs.backgroundColor, color: cs.color, borderColor: cs.borderColor, borderWidth: cs.borderWidth,
      fontSize: cs.fontSize, fontWeight: cs.fontWeight, borderRadius: cs.borderRadius, padding: cs.padding,
      html: pill.outerHTML.slice(0, 200),
    };
  });
});
console.log(JSON.stringify(d));
await browser.close();
