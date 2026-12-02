import { eventually, requireElement } from './slint_session.mjs';

const listRoute = '/app/sales-invoice';
const clean = (value) => String(value || '').replace(/\s+/g, ' ').trim();
const labelIs = (name) => (element) => element.accessibleLabel === name;
const isRow = (element) => element.accessibleRole === 'ListItem';

export async function nativeObservation(slint) {
  const elements = await slint.elements();
  const shellSearch = requireElement(elements, 'shell search', labelIs('Search or jump to'));
  // The packaged MCP server exposes rendered Text and geometry but has no testable properties.
  const shellCrumb = requireElement(elements, 'shell breadcrumb', (element) => {
    const { x, y } = element.absolutePosition || {};
    return element.accessibleRole === 'Text' && y === (shellSearch.absolutePosition.y - 9) &&
      x < shellSearch.absolutePosition.x && /^Home(?: \/ |$)/.test(element.accessibleLabel || '');
  });
  const breadcrumb = shellCrumb.accessibleLabel.split(' / ').map(clean);
  const contentX = shellCrumb.absolutePosition.x - 80;
  const form = elements.some(labelIs('Back to list'));
  const workspace = elements.some(labelIs('Refresh workspace'));
  const selected = form ? (breadcrumb[2] || '') : '';
  const slug = (text) => text.toLowerCase().replaceAll(' ', '-');
  let title = breadcrumb.at(-1);
  let route = `/app/${slug(title)}`;
  if (!workspace && breadcrumb[1] === 'Sales Invoice') {
    if (form) {
      const heading = requireElement(elements, 'form heading', (element) =>
        element.accessibleRole === 'Text' && element.absolutePosition?.x === contentX + 52 &&
        element.absolutePosition?.y === shellCrumb.absolutePosition.y + 56);
      if (!selected) throw new Error('native form has no selected invoice');
      title = clean(heading.accessibleLabel);
    }
    route = `${listRoute}${selected ? '/' + encodeURIComponent(selected) : ''}`;
  } else if (!workspace) {
    throw new Error('native navigation probe could not identify the rendered screen');
  }
  return { route, title, breadcrumb, selected };
}

export async function webObservation(page) {
  return page.evaluate(() => {
    const visible = (element) => element.getClientRects().length > 0;
    const title = [...document.querySelectorAll('.page-head .title-text')].find(visible)?.textContent.trim();
    if (!title) throw new Error('web route has no visible title');
    const breadcrumb = [...document.querySelectorAll('#navbar-breadcrumbs a')].filter(visible)
      .map((element) => element.textContent.trim()).filter(Boolean);
    const route = new URL(location.href).pathname;
    const parts = route.split('/');
    return { route, title, breadcrumb, selected: parts[2] === 'sales-invoice' && parts[3] ? decodeURIComponent(parts[3]) : '' };
  });
}

export async function nativeAction(slint, action) {
  if (action.op === 'key') {
    if (action.key === 'escape') return slint.key('\x1b');
    if (action.key !== 'ctrl+b') throw new Error(`unsupported read-only native key ${action.key}`);
    await slint.key('\x11', 'Press'); // Slint Control
    try { await slint.key('b'); } finally { await slint.key('\x11', 'Release'); }
    return;
  }
  const elements = await slint.elements();
  const control = { back: 'Back', forward: 'Forward', breadcrumb: 'Back to list' }[action.op];
  if (control) return slint.click(requireElement(elements, control, labelIs(control)));
  if (action.op === 'sidebar' || action.op === 'link') {
    return slint.click(requireElement(elements, action.title,
      (element) => element.accessibleRole === 'Button' && element.accessibleLabel === action.title));
  }
  if (action.op === 'row') {
    return slint.click(requireElement(elements, 'matching Sales Invoice row',
      (element) => isRow(element) && element.accessibleLabel === action.document));
  }
  throw new Error(`unsupported native navigation class ${action.op}`);
}

export async function webAction(page, action) {
  if (action.op === 'back') return page.goBack({ waitUntil: 'commit', timeout: 8000 });
  if (action.op === 'forward') return page.goForward({ waitUntil: 'commit', timeout: 8000 });
  if (action.op === 'key') return page.keyboard.press(action.key === 'ctrl+b' ? 'Control+b' : 'Escape');
  if (action.op === 'sidebar') {
    return page.locator('.workspace-sidebar-item:visible, .standard-sidebar-item:visible')
      .filter({ has: page.getByText(action.title, { exact: true }) }).first().click({ timeout: 8000 });
  }
  if (action.op === 'breadcrumb') {
    return page.locator(`#navbar-breadcrumbs a[href="${listRoute}"]:visible`).first().click({ timeout: 8000 });
  }
  if (action.op === 'link') return page.getByRole('link', { name: action.title, exact: true }).first().click({ timeout: 8000 });
  if (action.op === 'row') {
    return page.locator(`.list-row a[href="${listRoute}/${encodeURIComponent(action.document)}"]:visible`).first().click({ timeout: 8000 });
  }
  throw new Error(`unsupported web navigation class ${action.op}`);
}

export async function matchingInvoice(page) {
  const link = page.locator('.list-row a[href^="/app/sales-invoice/"]:visible').first();
  await link.waitFor({ timeout: 10000 });
  return decodeURIComponent((await link.getAttribute('href')).split('/').at(-1));
}

export function waitForRoute(read, route, side) {
  return eventually(async () => {
    try {
      const observation = await read();
      return observation.route === route ? observation : null;
    } catch {
      return null;
    }
  }, `${side} route ${route}`, 8000);
}
