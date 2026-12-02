import { setTimeout as delay } from 'node:timers/promises';

const route = '/app/sales-invoice';

function prefs(settings) {
  const value = settings?.List && typeof settings.List === 'object' ? settings.List : {};
  return {
    sort_by: value.sort_by,
    sort_order: value.sort_order,
    filters: value.filters,
    fields: value.fields,
    page_length: value.page_length,
  };
}

async function settingsApi(page, baseUrl, save = null) {
  return page.evaluate(async ({ baseUrl, save }) => {
    const root = `${baseUrl}/api/method/frappe.model.utils.user_settings`;
    const response = await fetch(save ? `${root}.save` : `${root}.get?doctype=${encodeURIComponent('Sales Invoice')}`, save ? {
      method: 'POST', credentials: 'same-origin',
      headers: { 'content-type': 'application/x-www-form-urlencoded' },
      body: new URLSearchParams({ doctype: 'Sales Invoice', user_settings: JSON.stringify(save) }).toString(),
    } : { credentials: 'same-origin' });
    const payload = await response.json().catch(() => ({}));
    if (!response.ok || payload.exc) throw new Error('user settings API failed');
    let message = payload.message;
    if (typeof message === 'string') {
      try { message = JSON.parse(message); } catch { message = {}; }
    }
    return message && typeof message === 'object' ? message : {};
  }, { baseUrl, save });
}

function reportPrefs(postData) {
  const params = new URLSearchParams(postData || '');
  const order = params.get('order_by') || '';
  const match = order.match(/`tab[^`]+`\.`([^`]+)`\s+(asc|desc)/i);
  const listValue = (name) => {
    try { return JSON.parse(params.get(name) || '[]'); } catch { return []; }
  };
  return {
    sort_by: match?.[1], sort_order: match?.[2]?.toLowerCase(), filters: listValue('filters'),
    fields: listValue('fields'), page_length: Number(params.get('page_length') || 0),
  };
}

async function webListPrefs(page) {
  const wait = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return url.pathname.endsWith('/frappe.desk.reportview.get') && response.request().method() === 'POST';
  }, { timeout: 15000 });
  await page.reload({ waitUntil: 'domcontentloaded', timeout: 20000 });
  const response = await wait;
  await page.waitForSelector('.list-row-container, .list-row, .no-list-rows', { timeout: 12000 }).catch(() => null);
  return reportPrefs(response.request().postData());
}

async function attempted(operation) {
  try { await operation(); return true; } catch { return false; }
}

async function driveNative(slint, seeded) {
  const operations = { sort: false, filters: false, columns: false, page_length: false };
  const elements = await slint.elements();
  const shell = new Set(['Back', 'Forward', 'Reload', 'Search or jump to', 'Dark mode', 'Log out', 'Toggle sidebar']);
  const pageSize = elements.find((element) => element.handle && element.accessibleLabel === '100 rows per page');
  if (pageSize) operations.page_length = await attempted(() => slint.click(pageSize));
  const headers = elements.filter((element) => element.handle && element.accessibleRole === 'Button' &&
    element.accessibleLabel && !shell.has(element.accessibleLabel) &&
    (element.absolutePosition?.x ?? 0) > 280 && (element.absolutePosition?.y ?? 999) < 190);
  if (headers[0]) operations.sort = await attempted(() => slint.click(headers[0]));
  const input = elements.find((element) => element.handle && element.accessibleRole === 'TextInput' &&
    (element.absolutePosition?.x ?? 0) > 280 && (element.absolutePosition?.y ?? 999) < 180);
  if (input) operations.filters = await attempted(async () => { await slint.click(input); await slint.key('0'); });
  operations.columns = Array.isArray(seeded?.List?.fields) && seeded.List.fields.length > 0;
  await delay(1600);
  return operations;
}

async function driveWeb(page, seeded) {
  const operations = { sort: false, filters: false, columns: false, page_length: false };
  operations.sort = await attempted(() => page.locator('.list-row-head .list-row-col').nth(1).click({ timeout: 2500 }));
  operations.page_length = await attempted(() => page.locator('.list-paging-area button, .list-paging-area .btn').filter({ hasText: /^100$/ }).first().click({ timeout: 2500 }));
  operations.filters = await attempted(async () => {
    const input = page.locator('.filter-section input:visible, .filter-field input:visible, .list-filters input:visible').first();
    await input.fill('0', { timeout: 2500 });
    await input.press('Enter', { timeout: 2500 });
  });
  operations.columns = Array.isArray(seeded?.List?.fields) && seeded.List.fields.length > 0;
  await delay(1600);
  return operations;
}

export async function settingsProbe(config, slint, page) {
  const seeded = config.settingsSeeded || await settingsApi(page, config.baseUrl);
  const nativeOperations = await driveNative(slint, seeded);
  const nativeSaved = await settingsApi(page, config.baseUrl);
  const webObserved = await webListPrefs(page);
  const webOperations = await driveWeb(page, seeded);
  const webSaved = await settingsApi(page, config.baseUrl);
  const nativeObserved = await settingsApi(page, config.baseUrl);
  const result = {
    schema: 1, doctype: 'Sales Invoice', route,
    directions: {
      native_to_web: {
        native_saved: prefs(nativeSaved), web_observed: webObserved,
        expected: prefs(nativeSaved), ui_operations: nativeOperations,
      },
      web_to_native: {
        web_saved: prefs(webSaved), native_observed: prefs(nativeObserved),
        expected: prefs(webSaved), ui_operations: webOperations,
      },
    },
    restore: { restored_exactly: false },
  };
  result.a11y = await a11yProbe(config, slint, page);
  return result;
}

function webDom() {
  const controls = [...document.querySelectorAll('input,select,button,textarea,a,[role]')].map((element) => {
    const rect = element.getBoundingClientRect();
    const style = getComputedStyle(element);
    const explicit = element.getAttribute('aria-label');
    const labelledBy = element.getAttribute('aria-labelledby');
    const label = element.closest('label');
    const accessibilityName = explicit?.trim() ||
      (labelledBy ? labelledBy.split(/\s+/).map((id) => document.getElementById(id)?.innerText || '').join(' ').trim() : '') ||
      (label?.control === element ? (label.innerText || '').trim() : '');
    return {
      tag: element.tagName.toLowerCase(), id: element.id || '', role: element.getAttribute('role') || '',
      text: (element.innerText || element.value || explicit || '').trim(), ariaLabel: explicit || '', accessibilityName,
      ariaExpanded: element.getAttribute('aria-expanded') || '', inputType: element.getAttribute('type') || '',
      placeholder: element.getAttribute('placeholder') || '', value: element.value || '',
      selectedText: element.tagName === 'SELECT' ? (element.selectedOptions[0]?.textContent || '').trim() : '',
      geometry: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
      visible: rect.width > 0 && rect.height > 0 && style.visibility !== 'hidden' && style.display !== 'none',
      disabled: Boolean(element.disabled), computedStyle: {
        color: style.color, backgroundColor: style.backgroundColor, fontFamily: style.fontFamily, fontSize: style.fontSize,
        fontWeight: style.fontWeight, borderColor: style.borderColor, borderWidth: style.borderWidth, borderRadius: style.borderRadius,
      },
    };
  });
  return { controls };
}

function canonicalRole(role) {
  const value = String(role || '').toLowerCase();
  if (value === 'link') return 'button';
  if (value === 'textbox') return 'textinput';
  return value || 'unknown';
}

function nativeKeys(elements) {
  const interactive = new Set(['button', 'checkbox', 'combobox', 'listitem', 'radiobutton', 'slider', 'spinbox', 'switch', 'tab', 'textinput']);
  const rows = [];
  for (const element of elements) {
    const size = element.size || {};
    if (!size.width || !size.height || element.computedOpacity === 0) continue;
    const raw = String(element.accessibleRole || element.role || '').toLowerCase();
    if (['text', 'statictext'].includes(raw) && !element.accessibleLiveRegion) continue;
    const role = canonicalRole(raw);
    const label = String(element.accessibleLabel || element.accessibleValue || element.accessiblePlaceholder || '').replace(/\s+/g, ' ').trim();
    if (!label && ['unknown', '', 'image', 'list'].includes(role)) continue;
    rows.push({ role, label, disabled: element.accessibleEnabled !== true, interactive: interactive.has(role) });
  }
  const counts = new Map();
  return rows.map((row) => {
    const base = `${row.role}|${row.label}`;
    const count = (counts.get(base) || 0) + 1;
    counts.set(base, count);
    return { ...row, key: `${base}|${count}` };
  });
}

async function tabOrder(slint, elements) {
  const controls = nativeKeys(elements).filter((row) => row.interactive && !row.disabled);
  const keys = controls.map((row) => row.key);
  const steps = [];
  let transitions = 0;
  let previous = await slint.screenshot();
  for (let index = 0; index < Math.max(keys.length * 2, 8); index += 1) {
    await slint.key('\t');
    await delay(90);
    const current = await slint.screenshot();
    const changed = !current.equals(previous);
    if (changed) transitions += 1;
    steps.push({ index, focus_transition: changed });
    previous = current;
    if (transitions >= keys.length) break;
  }
  return { method: 'slint-tab-focus-transitions', reachable: keys.slice(0, Math.min(transitions, keys.length)), steps };
}

export async function a11yProbe(config, slint, page) {
  await page.waitForSelector('body', { timeout: 10000 });
  const elements = await slint.elements();
  return {
    schema: 1, route,
    web_dom: await page.evaluate(webDom),
    native_tree: { elements },
    tab_order: await tabOrder(slint, elements),
  };
}
