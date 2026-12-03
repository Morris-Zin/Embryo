import fs from 'node:fs/promises';
import { eventually, listRowDocument, requireElement } from './slint_session.mjs';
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
  element.typeNamesAndIds?.some(({ id }) => id === 'FrappeListView::column-sort');

async function nativeList(slint, path, after = 0) {
  const request = await eventually(async () => (await nativeRequests(path))[after],
    'native Sales Invoice page request');
  const fields = await eventually(async () => {
    const elements = await slint.elements();
    if (!elements.some(listRowDocument)) return false;
    const headers = elements.filter(nativeHeader);
    return headers.length && headers.sort((a, b) => a.absolutePosition.x - b.absolutePosition.x)
      .map((element) => element.accessibleLabel);
  }, 'native rendered list headings');
  return effective(request, fields);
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
  const nativeBefore = await savedList(initialContext, config.baseUrl);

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
  const nativeSaved = await savedList(initialContext, config.baseUrl);
  const context = await initialContext.browser().newContext({
    viewport: { width: 1366, height: 768 }, storageState: verifiedStorage(config.baseUrl),
  });
  try {
    await serializeDeskReads(context, config.baseUrl);
    const page = await context.newPage();
    const webObserved = await webList(page, () => open(page));
    await page.evaluate(() => frappe.after_ajax());
    const webBefore = await savedList(context, config.baseUrl);

    const webId = page.locator('.list-row-head:visible [data-sort-by="name"]:visible').first();
    await webList(page, () => webId.click({ timeout: 5000 }));
    const webWrite = await webList(page, () => page.evaluate((doctype) => {
      // Use the same FilterArea controller invoked by Desk's filter controls.
      return cur_list.filter_area.add([[doctype, 'docstatus', '=', 1]]);
    }, doctype));
    const webFilters = [...webObserved.filters, [doctype, 'docstatus', '=', 1]];
    const webSaved = await eventually(async () => {
      const saved = await savedList(context, config.baseUrl);
      return saved.sort_by === webWrite.sort_by && saved.sort_order === webWrite.sort_order &&
        saved.filters?.some((filter) => filter[1] === 'docstatus') && saved;
    }, 'Desk to save the selected sort', 7000);

    await nativeAction(slint, { op: 'sidebar', title: 'Selling' });
    await waitForRoute(() => nativeObservation(slint), '/app/selling', 'native');
    const beforeRestore = await nativeRequests(trace);
    await nativeAction(slint, { op: 'link', title: 'Sales Invoice' });
    const nativeObserved = await nativeList(slint, trace, beforeRestore.length);
    return {
      schema: 3, doctype, route,
      initial: { native_observed: initialNative, web_observed: initialWeb },
      directions: {
        native_to_web: {
          before_saved: nativeBefore,
          // These edits exercise sort and filters. Desk uses separate column
          // settings and its page size selector does not persist List.page_length.
          expected_write: { sort_by: 'name', sort_order: 'asc', filters: nativeFilters },
          saved: nativeSaved, writer_observed: nativeWrite, reader_observed: webObserved,
        },
        web_to_native: {
          before_saved: webBefore,
          expected_write: { sort_by: 'name', sort_order: 'desc', filters: webFilters },
          saved: webSaved, writer_observed: webWrite, reader_observed: nativeObserved,
        },
      },
      restore: { restored_exactly: false },
    };
  } finally {
    await context.close();
  }
}

// Chromium computes visibility in the accessibility tree and resolves names
// (including associated labels and aria-labelledby) before we compare controls.
export async function webAccessibility(page) {
  const session = await page.context().newCDPSession(page);
  try {
    const { nodes } = await session.send('Accessibility.getFullAXTree');
    const controls = [];
    for (const node of nodes) {
      const role = canonicalRole(node.role?.value);
      if (node.ignored || !interactiveRoles.has(role)) continue;
      if (role === 'listitem' && !node.properties?.some(({ name, value }) => name === 'focusable' && value.value === true)) continue;
      let accessibilityName = node.name?.value || '';
      if (!accessibilityName && role === 'checkbox' && node.backendDOMNodeId) {
        const { node: dom } = await session.send('DOM.describeNode', { backendNodeId: node.backendDOMNodeId });
        const attributes = new Map();
        for (let i = 0; i < (dom.attributes?.length ?? 0); i += 2) {
          attributes.set(dom.attributes[i], dom.attributes[i + 1]);
        }
        // Desk leaves the checkbox unnamed, but gives it a stable document
        // association. Keep each occurrence and use that identity in parity.
        if (attributes.get('class')?.split(/\s+/).includes('list-row-checkbox') && attributes.get('data-name')) {
          accessibilityName = 'Select ' + attributes.get('data-name');
        }
      }
      controls.push({
        role: node.role.value,
        accessibilityName,
        disabled: node.properties?.some(({ name, value }) => name === 'disabled' && value.value === true) || false,
      });
    }
    // Desk delegates these cell actions to a click handler. Chromium exposes
    // href-less anchors as generic text, even though they apply actual filters.
    const pointerControls = await page.locator('a.filterable[data-filter]:not([href])').evaluateAll((elements) =>
      elements.filter((element) =>
        !element.closest('[aria-hidden="true"], [inert]') &&
        element.checkVisibility({ opacityProperty: true, visibilityProperty: true }) &&
        getComputedStyle(element).pointerEvents !== 'none' &&
        element.getBoundingClientRect().width > 0 && element.getBoundingClientRect().height > 0
      ).map((element) => ({ role: 'button', accessibilityName: element.innerText.trim(), disabled: false }))
    );
    return {
      source: 'chromium-ax-tree',
      controls: [...controls, ...pointerControls],
    };
  } finally {
    await session.detach();
  }
}

const interactiveRoles = new Set([
  'button', 'checkbox', 'combobox', 'listitem', 'radiobutton', 'slider', 'spinbox', 'switch', 'tab', 'textinput',
]);

function canonicalRole(role) {
  const value = String(role || '').toLowerCase().replace(/[-_]/g, '');
  if (['link', 'togglebutton', 'popupbutton'].includes(value)) return 'button';
  if (['textbox', 'searchbox'].includes(value)) return 'textinput';
  if (value === 'radio') return 'radiobutton';
  return value || 'unknown';
}

function nativeKeys(elements) {
  const rows = [];
  for (const element of elements) {
    const size = element.size || {};
    if (!size.width || !size.height || element.computedOpacity === 0) continue;
    const raw = String(element.accessibleRole || element.role || '').toLowerCase();
    if (['text', 'statictext'].includes(raw) && !element.accessibleLiveRegion) continue;
    const role = canonicalRole(raw);
    const label = String(element.accessibleLabel || '').replace(/\s+/g, ' ').trim();
    if (!label && ['unknown', '', 'image', 'list'].includes(role)) continue;
    rows.push({ role, label, disabled: element.accessibleEnabled === false, element });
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
  const expected = new Set(nativeKeys(elements)
    .filter((row) => interactiveRoles.has(row.role) && !row.disabled).map((row) => row.key));
  const identityByHandle = new Map(nativeKeys(elements).map(({ element, key }) => [JSON.stringify(element.handle), key]));
  const readFocus = (tree) => {
    const element = tree.find((entry) => entry.testableProperties?.some(
      ({ name, value }) => name === 'test-keyboard-focused' && value === true &&
        interactiveRoles.has(canonicalRole(entry.accessibleRole))
    ));
    return identityByHandle.get(JSON.stringify(element?.handle)) ?? null;
  };
  const reached = new Set();
  const steps = [];
  if (!elements.some((element) => element.testableProperties?.some(({ name }) => name === 'test-keyboard-focused'))) {
    return { method: 'slint-tab-focus-identities', reachable: [], steps };
  }
  let previous = readFocus(elements);
  for (let index = 0; index < Math.max(expected.size * 2, 8); index += 1) {
    await slint.key('\t');
    const focused = readFocus(await slint.elements());
    const changed = focused !== null && focused !== previous;
    steps.push({ index, focused, focus_transition: changed });
    if (changed && expected.has(focused)) {
      if (reached.has(focused)) break;
      reached.add(focused);
      if (reached.size === expected.size) break;
    }
    previous = focused;
  }
  return { method: 'slint-tab-focus-identities', reachable: [...reached], steps };
}

export async function a11yProbe(config, slint, page) {
  await page.waitForSelector('body', { timeout: 10000 });
  const elements = await slint.elements({ complete: true });
  return {
    schema: 1, route,
    web_dom: await webAccessibility(page),
    native_tree: { elements },
    tab_order: await tabOrder(slint, elements),
  };
}
