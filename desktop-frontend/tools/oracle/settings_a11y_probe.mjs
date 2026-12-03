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
  return result;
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
