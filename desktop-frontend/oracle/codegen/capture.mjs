import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { origin, withDesk } from './bench.mjs';
import { discover, fieldCatalog, forms, home, newForm } from './discover.mjs';
import { openCaptureRoute, setDeskTheme } from '../../tools/oracle/desk_session.mjs';
import { captureTokens, inputSelector, sample } from './sample.mjs';

const evidence = path.resolve(process.env.KHITMEE_CODEGEN_EVIDENCE || path.join(os.tmpdir(), 'khitmee-codegen-evidence'));
const envFile = process.env.KHITMEE_CODEGEN_ENV || 'E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64/khitmee.env';
const inventory = JSON.parse(await fs.readFile(new URL('./inventory.json', import.meta.url), 'utf8'));
const themes = ['light', 'dark'];
const only = process.argv.find((arg) => arg.startsWith('--only='))?.slice(7).split(',');
const wanted = (id) => !only || only.includes(id);
const empty = () => Object.fromEntries(themes.map((theme) => [theme, {}]));
const captures = empty();

async function writeCaptures() {
  for (const theme of themes) {
    const file = path.join(evidence, theme + '-samples.json');
    const prior = only ? await fs.readFile(file, 'utf8').then(JSON.parse, () => ({})) : {};
    for (const [name, states] of Object.entries(captures[theme])) {
      if (Object.keys(states).length) prior[name] = { ...prior[name], ...states };
    }
    const temporary = file + '.tmp';
    await fs.writeFile(temporary, JSON.stringify(prior));
    await fs.rename(temporary, file);
  }
}

async function dismissDialogs(page) {
  await page.evaluate(() => {
    for (let index = 0; index < 3; index++) window.frappe?.hide_msgprint?.();
    document.querySelectorAll('.modal.show [data-dismiss=modal], .modal.show [data-bs-dismiss=modal], .modal.show .close, .modal.show .btn-close')
      .forEach((button) => button.click());
  });
  await locator(page, '.modal.show').waitFor({ state: 'hidden', timeout: 1500 }).catch(() => {});
}

async function removeAlerts(page) {
  await page.evaluate(() => {
    document.querySelectorAll('.es-toast, .desk-alert, .frappe-alert, [data-sonner-toast], #alert-container .alert, [role=alert]')
      .forEach((item) => item.remove());
  });
}

function locator(page, selector) {
  return page.locator(selector).filter({ visible: true }).first();
}

async function locatorPreferringText(page, selector) {
  const items = page.locator(selector).filter({ visible: true });
  const count = await items.count();
  for (let index = 0; index < count; index++) {
    const item = items.nth(index);
    if ((await item.innerText().catch(() => '')).trim()) return item;
  }
  return items.first();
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
      if (row) {
        capture[state] = row;
        await writeCaptures();
      }
    } catch (error) {
      if (error.name !== 'TimeoutError') throw error;
      console.log(theme + ' ' + id + ' ' + state + ' could not be captured');
    }
  }
}

async function activateFieldState(page, name, state) {
  return page.evaluate(({ name, state }) => {
    const control = cur_frm.fields_dict[name] ??
      document.querySelector('.frappe-control[data-fieldname="' + name + '"]')?.fieldobj;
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
    const control = cur_frm.fields_dict[name] ??
      document.querySelector('.frappe-control[data-fieldname="' + name + '"]')?.fieldobj;
    if (!control) return;
    control.df.reqd = prior.required;
    control.df.read_only = prior.readOnly;
    control.refresh();
  }, { name, prior });
}

async function revealDisplayField(page, name) {
  return page.evaluate((key) => {
    const control = cur_frm.fields_dict[key];
    if (!control || !cur_frm.is_new()) return false;
    const { doc } = cur_frm;
    const previous = {
      value: doc[key] ?? null, hidden: control.df.hidden ?? 0,
      hiddenDueToDependency: control.df.hidden_due_to_dependency ?? 0,
    };
    const tab = control.$wrapper?.closest('.tab-pane').get(0);
    if (tab?.id) {
      const link = cur_frm.layout.wrapper.find('a[data-toggle=tab], a[data-bs-toggle=tab]').toArray()
        .find((item) => item.getAttribute('href') === '#' + tab.id);
      link?.click();
    }
    control.df.hidden = 0;
    control.df.hidden_due_to_dependency = 0;
    if (control.df.fieldtype === 'Read Only' && !doc[key]) doc[key] = 'Reference value';
    control.refresh();
    return previous;
  }, name);
}

async function restoreDisplayField(page, name, previous) {
  await page.evaluate(({ name, previous }) => {
    const control = cur_frm.fields_dict[name];
    cur_frm.doc[name] = previous.value;
    control.df.hidden = previous.hidden;
    control.df.hidden_due_to_dependency = previous.hiddenDueToDependency;
    control.refresh();
  }, { name, previous });
}

async function sampleDisabledAttribute(page, element, theme, id, source) {
  const input = locator(element, 'input:enabled, select:enabled, textarea:enabled, button:enabled');
  if (!(await input.count())) return;
  // A handle anchors the same element after the :enabled selector stops matching.
  const node = await input.elementHandle();
  await node.evaluate((item) => { item.disabled = true; });
  try {
    await runStates(page, element, theme, id, { ...source, interaction: 'native disabled property' }, ['disabled'], true);
  } finally {
    await node.evaluate((item) => { item.disabled = false; });
    await node.dispose();
  }
}

async function captureField(page, element, id, candidate, source, structural) {
  const interactive = !structural && !['html', 'table-grid', 'read-only'].includes(id);
  const measuredAsField = !structural && (interactive || id === 'read-only');
  const defaultStates = interactive || id === 'tab-break' ? ['default', 'hover', 'focus'] : ['default'];
  for (const theme of themes) {
    await setDeskTheme(page, theme);
    await runStates(page, element, theme, id, source, defaultStates, measuredAsField);
    if (id === 'read-only') {
      await runStates(page, element, theme, id, { ...source, interaction: 'read-only DocField' }, ['disabled'], true);
    }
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
    if (!captures[theme][id]?.disabled) await sampleDisabledAttribute(page, element, theme, id, source);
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
}

async function makeSyntheticField(page, id, type) {
  return page.evaluate(({ id, type }) => {
    const host = [...document.querySelectorAll('.form-column')]
      .find((item) => item.getClientRects().length) ?? document.querySelector('.form-layout');
    if (!host || !window.frappe?.ui?.form?.make_control) return null;
    const parent = document.createElement('div');
    parent.className = 'codegen-synthetic-field';
    host.appendChild(parent);
    const name = 'capture_' + id.replaceAll('-', '_');
    const df = {
      fieldname: name, fieldtype: type, label: type, hidden: 0, read_only: 0, reqd: 0, permlevel: 0,
    };
    const control = frappe.ui.form.make_control({ parent, df, doc: {} });
    if (!control) {
      parent.remove();
      return null;
    }
    control.refresh();
    if (type === 'Percent') {
      control.set_input('12.5');
      const input = control.$wrapper?.find('input').get(0);
      if (input) input.value = '12.5';
    }
    return { name };
  }, { id, type });
}

async function removeSyntheticField(page, name) {
  await page.evaluate((key) => {
    const control = document.querySelector('.frappe-control[data-fieldname="' + key + '"]');
    control?.remove();
  }, name);
}

async function captureSyntheticFields(page) {
  const synthetic = { percent: 'Percent', attach: 'Attach' };
  for (const [id, type] of Object.entries(synthetic)) {
    if (!wanted(id) || themes.every((theme) => captures[theme][id]?.default)) continue;
    const candidate = await makeSyntheticField(page, id, type);
    if (!candidate) continue;
    const selector = '.frappe-control[data-fieldname="' + candidate.name + '"]';
    const element = locator(page, selector);
    const source = {
      view: 'form', doctype: 'Sales Invoice', fieldType: type, selector,
      fieldName: candidate.name, setup: 'temporary local control; no metadata or document saved',
    };
    try {
      if (await element.count()) await captureField(page, element, id, candidate, source, false);
    } finally {
      await removeSyntheticField(page, candidate.name);
    }
    console.log('synthetic ' + id);
  }
}

async function captureFields(page) {
  await captureSyntheticFields(page);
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
      const candidates = catalog.filter((row) => row.type === type);
      const safeToReveal = ['attach', 'percent', 'read-only'].includes(id);
      const editable = !['html', 'table-grid', 'read-only'].includes(id) && !type.endsWith('Break');
      const candidate = (editable ? candidates.find((row) => row.editable && !row.readOnly) :
        candidates.find((row) => row.visible)) ??
        (safeToReveal || type.endsWith('Break') ? candidates.find((row) => !row.hidden) ?? candidates[0] : null);
      if (!candidate) continue;
      const selectors = {
        'section-break': '.form-section[data-fieldname], .section-head',
        'column-break': '.form-column[data-fieldname], .form-column',
        'tab-break': '.form-tabs-list .nav-link, .form-tabs .nav-link',
      };
      const selector = selectors[id] ?? '.frappe-control[data-fieldname="' + candidate.name + '"]';
      const element = locator(page, selector);
      const structural = Boolean(selectors[id]);
      const prior = safeToReveal && !(await element.count()) ? await revealDisplayField(page, candidate.name) : null;
      const source = {
        view: 'form', doctype, fieldType: type, selector,
        ...(structural ? {} : { fieldName: candidate.name }),
        ...(prior ? { setup: 'locally revealed DocField on unsaved form' } : {}),
      };
      try {
        if (!(await element.count())) continue;
        await captureField(page, element, id, candidate, source, structural);
      } finally {
        if (prior) await restoreDisplayField(page, candidate.name, prior);
      }
      console.log(doctype + ' ' + id);
    }
  }
}

async function captureChrome(page, group, fallbacks = {}) {
  for (const [id, [view, primarySelector]] of Object.entries(inventory.chrome)) {
    if (!wanted(id) || (view !== group && !fallbacks[id])) continue;
    const selector = fallbacks[id] || primarySelector;
    const textual = ["number-card", "shortcut-card", "chart-card", "dropdown-menu", "modal", "alert-toast"].includes(id);
    const element = textual ? await locatorPreferringText(page, selector) : locator(page, selector);
    if (!(await element.count())) continue;
    const source = { view: group, selector };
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
  await dismissDialogs(page);
  await locator(page, '.number-widget-box, .standard-sidebar-item').waitFor();
  await page.waitForFunction(() =>
    [...document.querySelectorAll('.number-widget-box, .shortcut-widget-box, .dashboard-widget-box, .chart-widget-box')]
      .some((item) => item.innerText.trim()), null, { timeout: 7000 }).catch(() => {});
  for (const theme of themes) {
    await setDeskTheme(page, theme);
    await captureTokens(page, evidence, theme);
  }
  await captureChrome(page, 'home');
  // Some seeded sites place cards on Selling instead of Home.
  if (['number-card', 'chart-card', 'shortcut-card'].some((id) => wanted(id) && !captures.light[id]?.default)) {
    await route(page, 'Workspaces', 'Selling');
    await locator(page, '.number-widget-box, .dashboard-widget-box, .shortcut-widget-box').waitFor({ timeout: 7000 }).catch(() => {});
    await page.waitForFunction(() =>
      [...document.querySelectorAll('.number-widget-box, .shortcut-widget-box, .dashboard-widget-box, .chart-widget-box')]
        .some((item) => item.innerText.trim()), null, { timeout: 7000 }).catch(() => {});
    await captureChrome(page, 'home');
  }
  await route(page, 'List', 'Sales Invoice', 'List');
  const row = locator(page, '.list-row a[data-doctype="Sales Invoice"][data-name]');
  await row.waitFor();
  await captureChrome(page, 'list');
  await captureChrome(page, 'list', {
    'indicator-pill': '.list-row .indicator-pill, .list-row .indicator',
  });
  const menu = locator(page, inventory.chrome['ghost-button'][1]);
  if (await menu.count() && wanted('dropdown-menu')) {
    await dismissDialogs(page);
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
    await page.evaluate(() => { frappe.show_alert({ message: 'Reference alert', indicator: 'green' }, 30); });
    await locator(page, inventory.chrome['alert-toast'][1]).waitFor({ timeout: 5000 }).catch(() => {});
    await captureChrome(page, 'toast');
    await removeAlerts(page);
  }
  await removeAlerts(page);
  const documentName = await row.getAttribute('data-name');
  await route(page, 'Form', 'Sales Invoice', documentName);
  await locator(page, '.form-layout').waitFor();
  const fallbackChrome = {
    breadcrumb: '.page-head a.es-breadcrumbs__item, #navbar-breadcrumbs a, .page-head .navbar-breadcrumbs a',
    'secondary-button': '.page-actions .secondary-action, .page-actions .btn-default:not(.menu-btn-group *)',
  };
  await captureChrome(page, 'document', Object.fromEntries(Object.entries(fallbackChrome).filter(
    ([name]) => !captures.light[name]?.default)));
  await captureFields(page);
  if (wanted('tree-row')) {
    await openCaptureRoute(page, origin, '/app/account/view/tree');
    await locator(page, inventory.chrome['tree-row'][1]).waitFor();
    await captureChrome(page, 'tree');
  }
  await writeCaptures();
}

await fs.mkdir(evidence, { recursive: true, mode: 0o700 });
await withDesk(evidence, envFile, (page) => process.argv.includes('--discover') ? discover(page, evidence) : capture(page));
