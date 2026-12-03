import fs from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import { eventually, requireElement } from './slint_session.mjs';
import { nativeAction, nativeObservation, waitForRoute } from './navigation.mjs';
import { serializeDeskReads, verifiedStorage } from './desk_session.mjs';

const route = '/app/sales-invoice';
const doctype = 'Sales Invoice';

async function savedList(context, baseUrl) {
  const url = new URL('/api/method/frappe.model.utils.user_settings.get', baseUrl);
  url.searchParams.set('doctype', doctype);
  const response = await context.request.get(url.href);
  if (!response.ok()) throw new Error('Desk user settings request failed');
  const { message } = await response.json();
  await response.dispose();
  return (typeof message === 'string' ? JSON.parse(message) : message)?.List || {};
}

function effective(request, fields) {
  const match = /\x60?(\w+)\x60?\s+(asc|desc)$/i.exec((request.order_by || '').split(',')[0]);
  if (!match || !Array.isArray(request.filters) || !Number(request.page_length) || !fields.length) {
    throw new Error('list observation lacks sort, filters, request length or rendered columns');
  }
  return { sort_by: match[1], sort_order: match[2].toLowerCase(),
    filters: request.filters, fields, page_length: Number(request.page_length) };
}

function waitWebList(page) {
  return page.waitForResponse((response) => {
    const url = new URL(response.url());
    const params = new URLSearchParams(response.request().postData() || url.search);
    return response.ok() && url.pathname.endsWith('/frappe.desk.reportview.get') &&
      params.get('doctype') === doctype && Number(params.get('start') || 0) === 0;
  }, { timeout: 15000 });
}

async function webList(page, trigger) {
  const pending = waitWebList(page);
  const [, response] = await Promise.all([trigger(), pending]);
  const params = new URLSearchParams(response.request().postData() || new URL(response.url()).search);
  const columns = page.locator('.list-row-head:visible .list-row-col[data-fieldname]:visible');
  await columns.first().waitFor();
  const fields = await columns.allTextContents();
  return effective({
    order_by: params.get('order_by'),
    filters: JSON.parse(params.get('filters')),
    page_length: params.get('page_length'),
  }, fields.map((text) => text.trim()).filter(Boolean));
}

async function nativeRequests(path) {
  const contents = await fs.readFile(path, 'utf8').catch((error) => {
    if (error.code === 'ENOENT') return '';
    throw error;
  });
  return contents.split('\n').filter(Boolean).map((line) => JSON.parse(line));
}

const nativeHeader = (element) => element.accessibleRole === 'Button' &&
  element.typeNamesAndIds?.some(({ id }) => id === 'FrappeListView::column-header');

async function nativeList(slint, path, after = 0) {
  const request = await eventually(async () => (await nativeRequests(path))[after],
    'native Sales Invoice page request');
  const fields = await eventually(async () => {
    const elements = await slint.elements();
    if (!elements.some((element) => element.accessibleRole === 'ListItem')) return false;
    const headers = elements.filter(nativeHeader);
    return headers.length && headers.sort((a, b) => a.absolutePosition.x - b.absolutePosition.x)
      .map((element) => element.accessibleLabel);
  }, 'native rendered list headings');
  return effective(request, fields);
}

function writtenPreferences(settings) {
  return Object.fromEntries(['sort_by', 'sort_order', 'filters'].map((key) => [key, settings[key]]));
}

export async function settingsProbe(config, slint, initialPage) {
  const trace = config.nativeListTrace;
  const initialContext = initialPage.context();
  const open = (page) => page.goto(new URL(route, config.baseUrl).href, {
    waitUntil: 'domcontentloaded', timeout: 20000,
  });
  const initialNative = await nativeList(slint, trace);
  const initialWeb = await webList(initialPage, () => open(initialPage));
  // Drain Desk's boot-time settings writes before the native edit.
  await initialPage.evaluate(() => frappe.after_ajax());
  await initialPage.close();

  const beforeNative = await nativeRequests(trace);
  const nativeId = requireElement(await slint.elements(), 'native ID header',
    (element) => nativeHeader(element) && element.accessibleLabel === 'ID');
  await slint.click(nativeId);
  await nativeList(slint, trace, beforeNative.length);
  const beforeFilter = await nativeRequests(trace);
  const idFilter = requireElement(await slint.elements(), 'native ID filter',
    (element) => element.accessibleRole === 'TextInput' && element.accessibleLabel === 'ID');
  await slint.click(idFilter);
  await slint.key('0');
  const nativeWrite = await nativeList(slint, trace, beforeFilter.length);
  const nativeFilters = [...initialNative.filters, [doctype, 'name', 'like', '%0%']];
  const nativeSaved = writtenPreferences(await savedList(initialContext, config.baseUrl));
  const context = await initialContext.browser().newContext({
    viewport: { width: 1366, height: 768 }, storageState: verifiedStorage(config.baseUrl),
  });
  try {
    await serializeDeskReads(context, config.baseUrl);
    const page = await context.newPage();
    const webObserved = await webList(page, () => open(page));

    const webId = page.locator('.list-row-head:visible [data-sort-by="name"]:visible').first();
    await webList(page, () => webId.click({ timeout: 5000 }));
    const webWrite = await webList(page, () => page.evaluate((doctype) => {
      // Use the same FilterArea controller invoked by Desk's filter controls.
      return cur_list.filter_area.add([[doctype, 'docstatus', '=', 1]]);
    }, doctype));
    const webFilters = [...webObserved.filters, [doctype, 'docstatus', '=', 1]];
    const webSaved = await eventually(async () => {
      const saved = writtenPreferences(await savedList(context, config.baseUrl));
      return saved.sort_by === webWrite.sort_by && saved.sort_order === webWrite.sort_order &&
        saved.filters?.some((filter) => filter[1] === 'docstatus') && saved;
    }, 'Desk to save the selected sort', 7000);

    await nativeAction(slint, { op: 'sidebar', title: 'Selling' });
    await waitForRoute(() => nativeObservation(slint), '/app/selling', 'native');
    const beforeRestore = await nativeRequests(trace);
    await nativeAction(slint, { op: 'link', title: 'Sales Invoice' });
    const nativeObserved = await nativeList(slint, trace, beforeRestore.length);
    return {
      schema: 2, doctype, route,
      initial: { native_observed: initialNative, web_observed: initialWeb },
      directions: {
        native_to_web: {
          expected_write: { sort_by: 'name', sort_order: 'asc', filters: nativeFilters },
          saved: nativeSaved, writer_observed: nativeWrite, reader_observed: webObserved,
        },
        web_to_native: {
          expected_write: { sort_by: 'name', sort_order: 'desc', filters: webFilters },
          saved: webSaved, writer_observed: webWrite, reader_observed: nativeObserved,
        },
      },
      restore: { restored_exactly: false },
      a11y: await a11yProbe(config, slint, page),
    };
  } finally {
    await context.close();
  }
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
