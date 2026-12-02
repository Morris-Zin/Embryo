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
await page.goto('http://127.0.0.1:18086/app/dock/erpnext');
await page.waitForTimeout(5000);
const data = await page.evaluate(() => {
  const controls = [...document.querySelectorAll('.form-layout .frappe-control')].slice(0, 10).map(el => {
    const r = el.getBoundingClientRect();
    const input = el.querySelector('input, textarea, .control-input');
    const ir = input ? input.getBoundingClientRect() : null;
    const col = el.closest('[class*="col"], .layout-column, .section-columns > div, .form-column');
    return { field: el.dataset.fieldname || '?', x: Math.round(r.x), w: Math.round(r.width), inputW: ir ? Math.round(ir.width) : 0, colCls: col ? col.className.slice(0, 60) : 'none', colW: col ? Math.round(col.getBoundingClientRect().width) : 0 };
  });
  const layout = document.querySelector('.form-layout');
  const section = document.querySelector('.form-section');
  return { controls, layoutW: layout ? Math.round(layout.getBoundingClientRect().width) : 0, layoutX: layout ? Math.round(layout.getBoundingClientRect().x) : 0, sectionW: section ? Math.round(section.getBoundingClientRect().width) : 0 };
});
console.log(JSON.stringify(data, null, 1));
await browser.close();
