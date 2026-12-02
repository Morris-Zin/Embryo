import { eventually, requireElement } from './slint_session.mjs';
import { deskRoute } from './desk_session.mjs';

const listRoute = '/app/sales-invoice';
const clean = (value) => String(value || '').replace(/\s+/g, ' ').trim();
const labelIs = (name) => (element) => element.accessibleLabel === name;
const isRow = (element) => element.accessibleRole === 'ListItem';

export async function nativeObservation(slint) {
  const elements = await slint.elements();
  const shellSearch = requireElement(elements, 'shell search', labelIs('Search or jump to'));
  const { x: searchX = 0, y: searchY = 0 } = shellSearch.absolutePosition || {};
  const back = requireElement(elements, 'shell back button', labelIs('Back'));
  const shellX = (back.absolutePosition?.x ?? 0) - 8;
  const crumbY = searchY - 9;
  const inCrumb = (element) => {
    const { x = 0, y = 0 } = element.absolutePosition || {};
    return y === crumbY && x >= shellX + 80 && x < searchX && clean(element.accessibleLabel);
  };
  const workspaceButton = elements.find((element) => element.accessibleRole === 'Button' && inCrumb(element));
  const crumbText = elements.find((element) => element.accessibleRole === 'Text' && inCrumb(element));
  const refresh = elements.find(labelIs('Refresh workspace'));
  const workspace = refresh && elements.find((element) => element.accessibleRole === 'Text' &&
    element.absolutePosition?.x === shellX + 24 &&
    element.absolutePosition?.y === (refresh.absolutePosition?.y ?? 0) - 10);
  const breadcrumb = [
    ...(workspaceButton ? [clean(workspaceButton.accessibleLabel).replace(/ *\/$/, '')] : []),
    ...(crumbText ? clean(crumbText.accessibleLabel).split(' / ') : []),
  ];
  if (!breadcrumb.length && workspace) breadcrumb.push(clean(workspace.accessibleLabel));
  if (!breadcrumb.length) throw new Error('native oracle could not read the shell breadcrumb');
  const form = elements.some(labelIs('Back to list'));
  let selected = '';
  const slug = (text) => text.toLowerCase().replaceAll(' ', '-');
  let title = workspace ? clean(workspace.accessibleLabel) : breadcrumb.at(-1);
  let route = `/app/${slug(title)}`;
  if (!workspace && breadcrumb.includes('Sales Invoice')) {
    if (form) {
      const heading = requireElement(elements, 'form heading', (element) =>
        element.accessibleRole === 'Text' && element.absolutePosition?.x === shellX + 52 &&
        element.absolutePosition?.y === crumbY + 56);
      const prefix = 'Sales Invoice / ';
      const identifier = requireElement(elements, 'form invoice identifier', (element) =>
        element.accessibleRole === 'Text' && element.absolutePosition?.x === shellX + 52 &&
        element.absolutePosition?.y === crumbY + 80 && element.accessibleLabel?.startsWith(prefix));
      selected = clean(identifier.accessibleLabel.slice(prefix.length));
      if (!selected) throw new Error('native form has no selected invoice');
      title = clean(heading.accessibleLabel);
    }
    route = `${listRoute}${selected ? '/' + encodeURIComponent(selected) : ''}`;
  } else if (!workspace) {
    throw new Error('native navigation probe could not identify the rendered screen');
  }
  return { route, title, breadcrumb, selected };
}

export async function openNativeHome(slint) {
  const ready = async () => {
    const observation = await nativeObservation(slint).catch(() => null);
    if (observation?.route !== '/app/home' || observation.title !== 'Home') return false;
    const elements = await slint.elements();
    return elements.some(labelIs('\u21bb Reload')) && !elements.some(labelIs('Guest'));
  };
  if (await ready()) return;
  await eventually(async () => (await slint.elements()).find((element) =>
    element.accessibleRole === 'Button' && element.accessibleLabel === 'Home' &&
    (element.absolutePosition?.y ?? 0) >= 48), 'native Home sidebar item', 15000);
  await nativeAction(slint, { op: 'sidebar', title: 'Home' });
  await eventually(ready, 'native Home workspace data', 18000);
}

export async function webObservation(page) {
  const route = await deskRoute(page);
  return page.evaluate((route) => {
    const visible = (element) => element.getClientRects().length > 0;
    const breadcrumb = [...document.querySelectorAll('.page-head .navbar-breadcrumbs li')].filter(visible)
      .map((element) => element.textContent.trim()).filter(Boolean);
    const heading = [...document.querySelectorAll('.page-head .title-text, .page-head .page-title')].find(visible);
    const title = heading?.textContent.trim();
    if (!title) throw new Error('web route has no visible title');
    const parts = route.split('/');
    return { route, title, breadcrumb, selected: parts[2] === 'sales-invoice' && parts[3] ? decodeURIComponent(parts[3]) : '' };
  }, route);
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
      (element) => element.accessibleRole === 'Button' && element.accessibleLabel === action.title &&
        (action.op !== 'sidebar' || (element.absolutePosition?.y ?? 0) >= 48)));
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
    return invoiceListLink(page).click({ timeout: 8000 });
  }
  if (action.op === 'link') return page.getByRole('link', { name: action.title, exact: true }).first().click({ timeout: 8000 });
  if (action.op === 'row') {
    return invoiceRowLink(page, action.document).click({ timeout: 8000 });
  }
  throw new Error(`unsupported web navigation class ${action.op}`);
}

export function invoiceListLink(page) {
  const nav = '.navbar-breadcrumbs';
  return page.locator(`${nav} a[href$="/sales-invoice"]:visible, ${nav} a[href$="/sales-invoice/view/list"]:visible`).first();
}

export function invoiceRowLink(page, document) {
  return page.locator(`.list-row a[href$="/sales-invoice/${encodeURIComponent(document)}"]:visible`).first();
}

export async function matchingInvoice(page) {
  const link = page.locator('.list-row a[data-doctype="Sales Invoice"][href*="/sales-invoice/"]:visible').first();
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
