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
await page.goto('http://127.0.0.1:18086/app/onboarding-step/Complete%20Quality%20Onboarding');
await page.waitForTimeout(4000);
const d = await page.evaluate(() => {
  const out = {};
  const expand = [...document.querySelectorAll('*')].filter((el) => el.children.length === 0 && el.textContent.trim() === 'Expand');
  out.expand = expand.map((el) => {
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    return { cls: el.className, x: Math.round(r.x), y: Math.round(r.y), h: Math.round(r.height), font: cs.fontSize, weight: cs.fontWeight, color: cs.color };
  });
  const md = document.querySelector('.frappe-control[data-fieldtype="Markdown Editor"]');
  if (md) {
    const r = md.getBoundingClientRect();
    out.mdControl = { y: Math.round(r.y), h: Math.round(r.height), html: md.innerHTML.slice(0, 500) };
    const ta = md.querySelector('textarea');
    if (ta) { const tr = ta.getBoundingClientRect(); out.textarea = { y: Math.round(tr.y), h: Math.round(tr.height) }; }
  }
  return out;
});
console.log(JSON.stringify(d, null, 1));
await browser.close();
