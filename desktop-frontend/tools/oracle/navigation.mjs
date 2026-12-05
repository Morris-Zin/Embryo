import { eventually, listRowDocument, requireElement } from './slint_session.mjs';
import { deskRoute } from './desk_session.mjs';
import { setTimeout as delay } from 'node:timers/promises';

const listRoute = '/app/sales-invoice';
const clean = (value) => String(value || '').replace(/\s+/g, ' ').trim();
const labelIs = (name) => (element) => element.accessibleLabel === name;
const hasId = (element, component, id) => element.typeNamesAndIds?.some((entry) =>
  entry.id === `${component}::${id}` || (entry.typeName === component && entry.id === id));
export const isShellSearch = (element) => element.accessibleRole === 'Button' &&
  ['Search', 'Search or jump to'].includes(element.accessibleLabel) &&
  ((element.absolutePosition?.y ?? 48) < 48 ||
    element.typeNamesAndIds?.some((entry) => entry.typeName === 'SidebarFocusTarget'));
const isWorkspaceContent = (element) =>
  ['Your Shortcuts', 'Key Metrics', 'Charts', 'Reports & Masters'].includes(element.accessibleLabel) ||
  ['shortcut-hit', 'number-hit'].some((id) => hasId(element, 'FrappeWorkspaceView', id));

function visibleInvoiceRows(elements) {
  const viewport = elements.find((element) => hasId(element, 'FrappeListView', 'list-scroll'));
  const top = viewport?.absolutePosition?.y;
  const bottom = top + viewport?.size?.height;
  return elements.filter((element) => {
    const center = element.absolutePosition?.y + element.size?.height / 2;
    return listRowDocument(element) && center >= top && center < bottom;
  });
}

export async function nativeObservation(slint) {
  const elements = await slint.elements();
  const formCrumb = elements.find((element) => hasId(element, 'FrappeFormView', 'doctype-breadcrumb') &&
    element.accessibleLabel === 'Back to list' && clean(element.accessibleValue));
  if (formCrumb) {
    const heading = requireElement(elements, 'loaded document heading', (element) =>
      hasId(element, 'FrappeFormView', 'document-title') && clean(element.accessibleLabel));
    const doctype = clean(formCrumb.accessibleValue);
    const selected = clean(heading.accessibleValue);
    const accessibleTitle = clean(heading.accessibleLabel);
    const documentSuffix = ` - ${selected}`;
    const title = selected && accessibleTitle.endsWith(documentSuffix)
      ? accessibleTitle.slice(0, -documentSuffix.length)
      : accessibleTitle;
    if (!selected && title !== `New ${doctype}`) throw new Error('native form has not loaded the document');
    const slug = encodeURIComponent(doctype.toLowerCase().replaceAll(' ', '-'));
    return {
      route: `/app/${slug}/${encodeURIComponent(selected || 'new')}`,
      title,
      breadcrumb: [doctype, title],
      selected,
    };
  }
  const shellSearch = requireElement(elements, 'shell search', isShellSearch);
  const { x: searchX = 0, y: searchY = 0 } = shellSearch.absolutePosition || {};
  const back = requireElement(elements, 'shell back button', labelIs('Back'));
  const shellX = (back.absolutePosition?.x ?? 0) - 8;
  const crumbY = searchY - 9;
  const crumbEnd = searchX > shellX + 80 ? searchX : Number.POSITIVE_INFINITY;
  const inCrumb = (element) => {
    const { x = 0, y = 0 } = element.absolutePosition || {};
    return y === crumbY && x >= shellX + 80 && x < crumbEnd && clean(element.accessibleLabel);
  };
  const workspaceButton = elements.find((element) => element.accessibleRole === 'Button' && inCrumb(element));
  const crumbText = elements.find((element) => element.accessibleRole === 'Text' && inCrumb(element));
  const routeSegments = crumbText ? clean(crumbText.accessibleLabel).split(' / ') : [];
  const activeWorkspace = workspaceButton && clean(workspaceButton.accessibleLabel).replace(/ *\/$/, '');
  const breadcrumb = [...(activeWorkspace ? [activeWorkspace] : []), ...routeSegments];
  if (!breadcrumb.length) throw new Error('native oracle could not read the shell breadcrumb');

  const renderedWorkspace = routeSegments.length === 1 && !activeWorkspace &&
    elements.some((element) => element.accessibleRole === 'Button' && element.accessibleItemSelected &&
      clean(element.accessibleLabel) === routeSegments[0]);
  if (!routeSegments.length || renderedWorkspace) {
    const title = renderedWorkspace ? routeSegments[0] : activeWorkspace;
    return { route: `/app/${title.toLowerCase().replaceAll(' ', '-')}`, title, breadcrumb, selected: '' };
  }
  if (routeSegments[0] === 'Stock Entry' && routeSegments.length === 1) {
    return { route: '/app/stock-entry', title: routeSegments[0], breadcrumb, selected: '' };
  }
  if (routeSegments.length !== 1 || routeSegments[0] !== 'Sales Invoice') {
    throw new Error('native navigation probe could not identify the rendered screen');
  }
  return { route: listRoute, title: routeSegments[0], breadcrumb, selected: '' };
}

export async function openNativeHome(slint) {
  const readWorkspace = async () => {
    const [heading] = await slint.elementsById('FrappeWorkspaceView::workspace-heading', { shallow: true });
    return heading?.accessibleValue === '/app/home' && heading.accessibleLabel === 'Home';
  };
  const ready = async () => {
    if (!await readWorkspace()) return false;
    const elements = await slint.elements();
    return elements.some(isWorkspaceContent) && !elements.some(labelIs('Guest'));
  };
  const onHome = await eventually(async () => {
    if (await readWorkspace()) return { value: true };
    const observation = await nativeObservation(slint).catch(() => null);
    return observation && { value: observation.route === '/app/home' };
  }, 'authenticated native workspace', 18000);
  if (!onHome.value) {
    await eventually(async () => (await slint.elements()).find((element) =>
      element.accessibleRole === 'Button' && element.accessibleLabel === 'Home' &&
      (element.absolutePosition?.y ?? 0) >= 48), 'native Home sidebar item', 8000);
    await nativeAction(slint, { op: 'sidebar', title: 'Home' });
  }
  await eventually(ready, 'native Home workspace data', 18000);
}

export async function webObservation(page) {
  const route = await deskRoute(page);
  return page.evaluate((route) => {
    const visible = (element) => element.getClientRects().length > 0;
    const crumbNodes = [...document.querySelectorAll('.navbar-breadcrumbs .es-breadcrumbs__item')].filter(visible);
    const breadcrumb = crumbNodes.map((node) => (node.innerText || node.getAttribute('aria-label') || '').trim())
      .filter(Boolean);
    // Current Desk renders the page title as the last breadcrumb item.
    const title = breadcrumb.at(-1) ||
      [...document.querySelectorAll('.page-head .title-text')].find(visible)?.textContent.trim();
    if (!title) throw new Error('web route has no visible title');
    const parts = route.split('/');
    const isForm = window.frappe?.get_route?.()?.[0] === 'Form';
    const selected = isForm && parts[3] ? decodeURIComponent(parts[3]) : '';
    if (selected && (window.cur_frm?.doc?.name !== selected || crumbNodes.length < 2)) {
      throw new Error('Edge has not rendered the selected invoice');
    }
    // Desk generates a random, local-only document name for an unsaved draft.
    // Native routes the same draft to /new until the server assigns a name.
    if (selected && window.cur_frm.doc.__islocal) {
      return { route: `/app/${parts[2]}/new`, title, breadcrumb, selected: '' };
    }
    return { route, title, breadcrumb, selected };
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
  if (action.op === 'breadcrumb') {
    return slint.activate(requireElement(elements, 'Back to list', labelIs('Back to list')));
  }
  const control = { back: 'Back', forward: 'Forward' }[action.op];
  if (control) return slint.click(requireElement(elements, control, labelIs(control)));
  if (action.op === 'sidebar' || action.op === 'link') {
    const find = async () => (await slint.elements()).find((element) =>
      element.accessibleRole === 'Button' && element.accessibleLabel === action.title &&
      (element.absolutePosition?.y ?? 0) >= 48);
    let target;
    if (action.op === 'link') {
      await eventually(async () => (await slint.elements()).some(isWorkspaceContent),
      'native workspace content', 8000);
      const { width, height } = slint.properties.size;
      const position = { x: Math.floor(width / 2), y: Math.floor(height / 2) };
      // Playwright scrolls a clicked workspace link into view. Slint exposes
      // only the visible controls, so walk the workspace viewport to find it.
      for (let index = 0; index < 8 && !(target = await find()); index += 1) {
        await slint.scroll(position, -Math.floor(height / 2));
        await delay(120);
      }
    }
    target ??= await eventually(find, `native ${action.op} control ${action.title}`, 8000);
    return slint.click(target);
  }
  if (action.op === 'row') {
    const row = await eventually(async () => visibleInvoiceRows(await slint.elements()).find((element) =>
      listRowDocument(element) === action.document), 'matching Sales Invoice row', 8000);
    return slint.click(row);
  }
  throw new Error(`unsupported native navigation class ${action.op}`);
}

export async function webAction(page, action) {
  if (action.op === 'back') return page.goBack({ waitUntil: 'commit', timeout: 8000 });
  if (action.op === 'forward') return page.goForward({ waitUntil: 'commit', timeout: 8000 });
  if (action.op === 'key') return page.keyboard.press(action.key === 'ctrl+b' ? 'Control+b' : 'Escape');
  if (action.op === 'sidebar') {
    const label = { name: action.title, exact: true };
    const sidebar = page.locator('.workspace-sidebar-item:visible, .standard-sidebar-item:visible')
      .filter({ has: page.getByText(action.title, { exact: true }) }).first();
    if (await sidebar.isVisible()) return sidebar.click({ timeout: 8000 });
    // The current Desk puts other workspace shells in an edge-reveal dock.
    await page.mouse.move(0, Math.floor(page.viewportSize().height / 2));
    return page.locator('#desk-dock').getByRole('button', label).click({ timeout: 8000 });
  }
  if (action.op === 'breadcrumb') {
    return invoiceListLink(page).click({ timeout: 8000 });
  }
  if (action.op === 'link') {
    await page.mouse.move(Math.floor(page.viewportSize().width / 2), 80);
    const slug = new URL(action.target, page.url()).pathname.split('/').at(-1);
    const link = page.locator(`a[data-link-type="DocType"][href$="/${slug}"]:visible`)
      .and(page.getByRole('link', { name: action.title, exact: true }));
    // The workspace breadcrumb paints before its cards and links have loaded.
    return link.first().click({ timeout: 20000 });
  }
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

export async function matchingInvoices(page, slint) {
  const links = page.locator('.list-row a[data-doctype="Sales Invoice"][href*="/sales-invoice/"]:visible');
  await links.first().waitFor({ timeout: 10000 });
  const webNames = await links.evaluateAll((elements) =>
    elements.map((element) => decodeURIComponent(new URL(element.href).pathname.split('/').at(-1))));
  const nativeRows = new Map(visibleInvoiceRows(await slint.elements()).map((row) => [listRowDocument(row), row]));
  const shared = new Map([...new Set(webNames)].filter((name) => nativeRows.has(name))
    .map((name) => [name, nativeRows.get(name).accessibleLabel]));
  if (!shared.size) throw new Error('Edge and native lists have no common rendered Sales Invoice');
  return shared;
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
