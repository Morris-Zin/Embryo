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
await page.goto('http://127.0.0.1:18086/app/item-tax-template/Cambodia%20Tax%20-%20KMD');
await page.waitForTimeout(4000);
const d = await page.evaluate(() => {
  const controls = [...document.querySelectorAll('.frappe-control')].slice(0, 10).map((el) => {
    const r = el.getBoundingClientRect();
    const input = el.querySelector('input, textarea, .control-input');
    const ir = input ? input.getBoundingClientRect() : null;
    return {
      ft: el.getAttribute('data-fieldtype'),
      y: Math.round(r.y), h: Math.round(r.height),
      inputY: ir ? Math.round(ir.y) : null, inputH: ir ? Math.round(ir.height) : null,
    };
  });
  const sections = [...document.querySelectorAll('.form-section')].slice(0, 4).map((el) => {
    const r = el.getBoundingClientRect();
    return { y: Math.round(r.y), h: Math.round(r.height) };
  });
  return { controls, sections };
});
console.log(JSON.stringify(d));
await browser.close();
