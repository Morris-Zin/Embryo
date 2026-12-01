import { createRequire } from 'node:module';
const require = createRequire(new URL('../../perf-suite/browser/package.json', import.meta.url));
const { chromium } = require('@playwright/test');
const pw = process.env.ADMIN_PASSWORD;
const browser = await chromium.launch();
const page = await browser.newPage();
await page.goto('http://127.0.0.1:18086/login');
await page.fill('#login_email', 'Administrator');
await page.fill('#login_password', pw);
await page.click('.btn-login, button[type="submit"]');
await page.goto('http://127.0.0.1:18086/app/stock-ledger-entry');
await page.waitForTimeout(5000);
const out = await page.evaluate(async () => {
  const r = await fetch('/api/resource/List View Settings?filters=[["doctype","=","Stock Ledger Entry"]]&fields=["*"]', {headers:{'X-Frappe-CSRF-Token': frappe.csrf_token}});
  const j = await r.json();
  let settings = null;
  if (j.data?.length) {
    const r2 = await fetch('/api/resource/List View Settings/' + encodeURIComponent(j.data[0].name));
    settings = (await r2.json()).data;
  }
  // also check the doctype meta in_list_view widths
  const meta = (typeof frappe.get_meta==='function') ? frappe.get_meta('Stock Ledger Entry') : (cur_list?.meta || cur_meta);
  const lv = meta.fields.filter(f=>f.in_list_view).map(f=>({fn:f.fieldname,label:f.label,width:f.width,ft:f.fieldtype}));
  return { settings: settings ? {fields: settings.fields, total: settings.total_fields, disable_scrolling: settings.disable_scrolling} : null, lv };
});
console.log(JSON.stringify(out, null, 1));
await browser.close();
