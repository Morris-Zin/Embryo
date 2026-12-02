import fs from 'node:fs/promises';
import { origin } from './bench.mjs';

export const forms = [
  'Sales Invoice', 'Item', 'Event', 'Custom Field', 'Client Script',
  'Notification', 'Print Format', 'Workflow Action', 'System Settings',
  'ToDo', 'Email Account', 'Customize Form', 'Communication', 'Leave Application',
  'Pricing Rule', 'Sales Person', 'Job Applicant', 'Web Page', 'Website Theme',
  'Letter Head', 'Data Import', 'Website Settings', 'Auto Repeat', 'Salary Structure',
];

export async function home(page) {
  const response = await page.goto(origin + '/app/home', { waitUntil: 'domcontentloaded' });
  if (!response?.ok()) throw new Error('Desk home returned HTTP ' + response?.status());
  await page.waitForFunction(() => window.frappe?.get_route?.()[0] === 'Workspaces');
  await page.evaluate(() => document.fonts.ready.then(() => true));
}

export async function newForm(page, doctype) {
  await page.evaluate(async (name) => {
    await frappe.model.with_doctype(name);
    if (frappe.get_meta(name).issingle) {
      await frappe.set_route('Form', name, name);
    } else {
      const doc = frappe.model.get_new_doc(name);
      await frappe.set_route('Form', name, doc.name);
    }
  }, doctype);
  await page.waitForFunction((name) => window.cur_frm?.doctype === name &&
    Boolean(cur_frm.layout?.wrapper?.is(':visible')), doctype, { timeout: 8000 });
}

export async function fieldCatalog(page) {
  return page.evaluate(() => cur_frm.meta.fields.map((df) => ({
    type: df.fieldtype, name: df.fieldname,
    required: Boolean(df.reqd), readOnly: Boolean(df.read_only),
    hidden: Boolean(df.hidden), visible: Boolean(cur_frm.fields_dict[df.fieldname]?.$wrapper?.is(':visible')),
  })));
}

export async function discover(page, evidence) {
  await home(page);
  const catalog = {};
  for (const doctype of forms) {
    try {
      await newForm(page, doctype);
      catalog[doctype] = await fieldCatalog(page);
    } catch {
      catalog[doctype] = [];
    }
  }
  await fs.writeFile(evidence + '/catalog.json', JSON.stringify(catalog, null, 2));
}
