import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { withDesk } from './bench.mjs';
import { discover, fieldCatalog, forms, home, newForm } from './discover.mjs';
import { setDeskTheme } from '../../tools/oracle/desk_session.mjs';
import { captureTokens, inputSelector, sample } from './sample.mjs';

const evidence = path.resolve(process.env.KHITMEE_CODEGEN_EVIDENCE || path.join(os.tmpdir(), 'khitmee-codegen-evidence'));
const envFile = process.env.KHITMEE_CODEGEN_ENV || 'E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64/khitmee.env';
const inventory = JSON.parse(await fs.readFile(new URL('./inventory.json', import.meta.url), 'utf8'));
const themes = ['light', 'dark'];
const only = process.argv.find((arg) => arg.startsWith('--only='))?.slice(7).split(',');
const wanted = (id) => !only || only.includes(id);
const empty = () => Object.fromEntries(themes.map((theme) => [theme, {}]));
const captures = empty();

function locator(page, selector) {
  return page.locator(selector).filter({ visible: true }).first();
}

async function route(page, ...parts) {
  await page.evaluate((value) => frappe.set_route(...value), parts);
}

async function runStates(page, element, theme, id, source, states, field = false) {
  const capture = captures[theme][id] ??= {};
  for (const state of states) {
    if (capture[state]) continue;
    try {
      const row = await sample(page, element, evidence, theme + '--' + id, state, source, field);
      if (row) capture[state] = row;
    } catch (error) {
      if (error.name !== 'TimeoutError') throw error;
      console.log(theme + ' ' + id + ' ' + state + ' could not be captured');
    }
  }
}

async function activateFieldState(page, name, state) {
  return page.evaluate(({ name, state }) => {
    const control = cur_frm.fields_dict[name];
    if (!control) return false;
    const prior = { required: control.df.reqd ?? 0, readOnly: control.df.read_only ?? 0 };
    if (state === 'required') {
      if (control.df.read_only || control.df.fieldtype === 'Read Only') return false;
      control.df.reqd = 1;
    }
    if (state === 'disabled') control.df.read_only = 1;
    control.refresh();
    return prior;
  }, { name, state });
}

async function restoreField(page, name, prior) {
  await page.evaluate(({ name, prior }) => {
    const control = cur_frm.fields_dict[name];
    control.df.reqd = prior.required;
    control.df.read_only = prior.readOnly;
    control.refresh();
  }, { name, prior });
}

async function captureFields(page) {
  for (const doctype of forms) {
    const pending = Object.values(inventory.fields).filter((id) =>
      wanted(id) && !themes.every((theme) => captures[theme][id]?.default));
    if (pending.length === 0) break;
    let catalog;
    try {
      await newForm(page, doctype);
      catalog = await fieldCatalog(page);
    } catch {
      console.log('Could not open ' + doctype + ' form');
      continue;
    }
    for (const [type, id] of Object.entries(inventory.fields)) {
      if (!pending.includes(id)) continue;
      const candidates = catalog.filter((row) => row.type === type && !row.hidden);
      const candidate = candidates.find((row) => row.visible && !row.readOnly) ??
        candidates.find((row) => row.visible) ?? (type.endsWith('Break') ? candidates[0] : null);
      if (!candidate) continue;
      const selectors = {
        'section-break': '.form-section[data-fieldname], .section-head',
        'column-break': '.form-column[data-fieldname], .form-column',
        'tab-break': '.form-tabs-list .nav-link, .form-tabs .nav-link',
      };
      const selector = selectors[id] ?? '.frappe-control[data-fieldname="' + candidate.name + '"]';
      const element = locator(page, selector);
      if (!(await element.count())) continue;
      const structural = Boolean(selectors[id]);
      const source = {
        view: 'form', doctype, fieldType: type, selector,
        ...(structural ? {} : { fieldName: candidate.name }),
      };
      const interactive = !structural && !['html', 'table-grid', 'read-only'].includes(id);
      const defaultStates = interactive || id === 'tab-break' ? ['default', 'hover', 'focus'] : ['default'];
      for (const theme of themes) {
        await setDeskTheme(page, theme);
        await runStates(page, element, theme, id, source, defaultStates, !structural);
        if (!interactive) continue;
        for (const state of ['disabled', 'required']) {
          if (state === 'required' && id === 'field-button') continue;
          const prior = await activateFieldState(page, candidate.name, state);
          if (!prior) continue;
          try {
            if (await element.count()) {
              await runStates(page, element, theme, id, {
                ...source, interaction: 'local ' + (state === 'required' ? 'reqd' : 'read_only') + ' metadata',
              }, [state], true);
            }
          } finally {
            await restoreField(page, candidate.name, prior);
          }
        }
        if (id === 'check') {
          const check = element.locator('input[type=checkbox]').first();
          if (await check.count()) {
            const initial = await check.isChecked();
            await check.evaluate((node) => { node.checked = true; });
            try {
              await runStates(page, element, theme, id, { ...source, interaction: 'native checked property' }, ['checked'], true);
            } finally {
              await check.evaluate((node, value) => { node.checked = value; }, initial);
            }
          }
        }
      }
      console.log(doctype + ' ' + id);
    }
  }
}

async function captureChrome(page, group) {
  for (const [id, [view, selector]] of Object.entries(inventory.chrome)) {
    if (!wanted(id) || view !== group) continue;
    const element = locator(page, selector);
    if (!(await element.count())) continue;
    const source = { view, selector };
    const states = ['default', 'hover'];
    if (['sidebar-item', 'breadcrumb', 'primary-button', 'secondary-button', 'ghost-button'].includes(id)) states.push('focus');
    for (const theme of themes) {
      await setDeskTheme(page, theme);
      await runStates(page, element, theme, id, source, states);
      if (id.endsWith('-button') && await element.evaluate((node) => node instanceof HTMLButtonElement)) {
        const initial = await element.isDisabled();
        await element.evaluate((node) => { node.disabled = true; });
        try {
          await runStates(page, element, theme, id, { ...source, interaction: 'native disabled property' }, ['disabled']);
        } finally {
          await element.evaluate((node, value) => { node.disabled = value; }, initial);
        }
      }
    }
  }
}

async function capture(page) {
  await home(page);
  await locator(page, '.number-widget-box, .standard-sidebar-item').waitFor();
  for (const theme of themes) {
    await setDeskTheme(page, theme);
    await captureTokens(page, evidence, theme);
  }
  await captureChrome(page, 'home');
  // Some seeded sites place cards on Selling instead of Home.
  if (['number-card', 'chart-card', 'shortcut-card'].some((id) => wanted(id) && !captures.light[id]?.default)) {
    await route(page, 'Workspaces', 'Selling');
    await locator(page, '.number-widget-box, .dashboard-widget-box, .shortcut-widget-box').waitFor({ timeout: 7000 }).catch(() => {});
    await captureChrome(page, 'home');
  }
  await route(page, 'List', 'Sales Invoice', 'List');
  const row = locator(page, '.list-row a[data-doctype="Sales Invoice"][data-name]');
  await row.waitFor();
  await captureChrome(page, 'list');
  const menu = locator(page, inventory.chrome['ghost-button'][1]);
  if (await menu.count() && wanted('dropdown-menu')) {
    await menu.click();
    await captureChrome(page, 'menu');
    await page.keyboard.press('Escape');
    if (await locator(page, inventory.chrome['dropdown-menu'][1]).count()) await menu.click();
  }
  if (wanted('modal')) {
    await page.evaluate(() => frappe.msgprint({ title: 'Desk preview', message: 'Reference dialog', indicator: 'blue' }));
    await locator(page, inventory.chrome.modal[1]).waitFor({ timeout: 5000 }).catch(() => {});
    await captureChrome(page, 'modal');
    await page.evaluate(() => frappe.hide_msgprint());
  }
  if (wanted('alert-toast')) {
    await page.evaluate(() => frappe.show_alert({ message: 'Reference alert', indicator: 'green' }, 30));
    await locator(page, inventory.chrome['alert-toast'][1]).waitFor({ timeout: 5000 }).catch(() => {});
    await captureChrome(page, 'toast');
    await page.evaluate(() => document.querySelectorAll('.desk-alert').forEach((item) => item.remove()));
  }
  const documentName = await row.getAttribute('data-name');
  await route(page, 'Form', 'Sales Invoice', documentName);
  await locator(page, '.form-layout').waitFor();
  await captureChrome(page, 'document');
  await captureFields(page);
  for (const theme of themes) {
    const file = path.join(evidence, theme + '-samples.json');
    const prior = only ? await fs.readFile(file, 'utf8').then(JSON.parse, () => ({})) : {};
    await fs.writeFile(file, JSON.stringify({ ...prior, ...captures[theme] }));
  }
}

await fs.mkdir(evidence, { recursive: true, mode: 0o700 });
await withDesk(evidence, envFile, (page) => process.argv.includes('--discover') ? discover(page, evidence) : capture(page));
