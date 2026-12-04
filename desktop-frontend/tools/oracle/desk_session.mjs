import { createRequire } from 'node:module';
import { setTimeout as delay } from 'node:timers/promises';

const require = createRequire(new URL('../../../perf-suite/browser/package.json', import.meta.url));
export const { chromium } = require('@playwright/test');

export async function connectEdge(port = process.env.KHITMEE_VERIFY_EDGE_PORT, channel = 'msedge') {
  return port
    ? chromium.connectOverCDP(`http://127.0.0.1:${port}`, { timeout: 8000 })
    : chromium.launch({ channel, headless: true, timeout: 12000 });
}

export async function serializeDeskReads(context, baseUrl, { fixedInvoicePage = false } = {}) {
  const origin = new URL(baseUrl).origin;
  let previous = Promise.resolve();
  // The perf bench admits one request at a time through its general Desk pool.
  // Leave static assets and sockets on their normal paths.
  await context.route((url) => url.origin === origin &&
    /^\/(?:app|desk|api|files|private\/files)(?:\/|$)/.test(url.pathname), async (route) => {
    const serve = previous.then(async () => {
      const report = new URL(route.request().url()).pathname.endsWith('/frappe.desk.query_report.run');
      const fetchOptions = { maxRedirects: 0, timeout: report ? 55000 : 25000 };
      const request = route.request();
      const url = new URL(request.url());
      if (fixedInvoicePage && url.pathname.endsWith('/frappe.desk.reportview.get')) {
        const query = request.method() === 'POST' ? new URLSearchParams(request.postData()) : url.searchParams;
        if (query.get('doctype') === 'Sales Invoice') {
          query.set('order_by', '`tabSales Invoice`.`name` desc');
          query.set('filters', '[]');
          query.set('start', '0');
          query.set('page_length', '20');
          if (request.method() === 'POST') fetchOptions.postData = query.toString();
          else fetchOptions.url = url.href;
        }
      }
      const read = request.method() === 'GET' || url.pathname.endsWith('/frappe.desk.reportview.get') || report;
      const send = () => route.fetch(fetchOptions);
      const response = read ? await withRateLimitRetry(send) : await send();
      try { await route.fulfill({ response }); } finally { await response.dispose(); }
    });
    previous = serve.catch(() => {});
    try { await serve; } catch { await route.abort().catch(() => {}); }
  });
}

const verifiedContexts = new Map();

function checkSessionOrigin(baseUrl) {
  const configured = process.env.KHITMEE_VERIFY_DESK_URL || process.env.KHITMEE_ERP_URL || 'http://127.0.0.1:18087';
  if (new URL(configured).origin !== new URL(baseUrl).origin) {
    throw new Error('web oracle session origin does not match the capture origin');
  }
}

export function verifiedStorage(baseUrl) {
  const state = process.env.KHITMEE_VERIFY_EDGE_STORAGE;
  if (!state) return verifiedContexts.get(new URL(baseUrl).origin);
  checkSessionOrigin(baseUrl);
  try {
    return JSON.parse(state);
  } catch {
    throw new Error('web oracle storage state is malformed');
  }
}

async function withRateLimitRetry(send) {
  for (const backoff of [1000, 3000, 8000, 15000, 0]) {
    const response = await send();
    if (response.status() !== 429 || !backoff) return response;
    const seconds = Number(response.headers()['retry-after']);
    await response.dispose();
    await delay(Math.max(backoff, Number.isFinite(seconds) ? Math.min(seconds * 1000, 30000) : 0));
  }
}

export async function authenticate(context, baseUrl) {
  if (verifiedStorage(baseUrl)) return;
  const expectedUser = process.env.KHITMEE_ERP_USER || process.env.KHITMEE_ERP_USERNAME || process.env.ERPNEXT_USERNAME;
  const password = process.env.KHITMEE_ERP_PASS || process.env.KHITMEE_ERP_PASSWORD || process.env.ERPNEXT_PASSWORD || process.env.ADMIN_PASSWORD;
  const options = { timeout: 10000, maxRedirects: 0 };
  const sid = process.env.KHITMEE_VERIFY_SID;
  if (sid) {
    checkSessionOrigin(baseUrl);
    await context.addCookies([{ name: 'sid', value: sid, url: baseUrl }]);
  } else {
    if (!expectedUser || !password) throw new Error('web oracle credentials are missing');
    const login = await withRateLimitRetry(() => context.request.post(`${baseUrl}/api/method/login`, {
      ...options,
      form: { usr: expectedUser, pwd: password },
    }));
    if (!login.ok()) throw new Error(`web oracle login failed with HTTP ${login.status()}`);
  }
  const identityUrl = `${baseUrl}/api/method/frappe.auth.get_logged_user`;
  const response = await withRateLimitRetry(() => context.request.get(identityUrl, options));
  if (!response.ok()) throw new Error(`web oracle identity endpoint returned HTTP ${response.status()}`);
  const { message: activeUser } = await response.json();
  if (!activeUser || activeUser === 'Guest' || (expectedUser && activeUser.toLowerCase() !== expectedUser.toLowerCase())) {
    throw new Error('web oracle did not authenticate the configured user');
  }
  verifiedContexts.set(new URL(baseUrl).origin, await context.storageState());
}

export async function openDesk(page, baseUrl, route) {
  const expected = new URL(route, baseUrl);
  if (expected.origin !== new URL(baseUrl).origin || !/^\/app(?:\/|$)/.test(expected.pathname)) {
    throw new Error('web oracle requires a Desk route on the configured origin');
  }
  const response = await page.goto(expected.href, { waitUntil: 'commit', timeout: 35000 });
  if (!response?.ok()) throw new Error(`web oracle Desk returned HTTP ${response?.status()}`);
  await page.locator('.page-head:visible').first().waitFor({ timeout: 20000 });
  const actual = new URL(page.url());
  const expectedPath = expected.pathname.replace(/\/$/, '');
  const observed = await deskRoute(page);
  if (actual.origin !== expected.origin || (observed !== expectedPath &&
      !(expectedPath === '/app' && observed === '/app/home'))) {
    throw new Error(`web oracle reached ${actual.pathname} instead of ${expected.pathname}`);
  }
}

export function deskRoute(page) {
  return page.evaluate(() => {
    // Desk may redirect /app URLs to /desk and add a workspace prefix.
    if (!/^\/(app|desk)(\/|$)/.test(location.pathname)) throw new Error('Edge is outside Desk');
    const route = window.frappe?.get_route?.();
    if (!Array.isArray(route) || !route.length) throw new Error('Edge did not expose a routed Desk page');
    const [kind, name, detail] = route;
    const slug = (value) => encodeURIComponent(value.toLowerCase().replaceAll(' ', '-'));
    if (kind === 'Workspaces' && route.length === 2) return `/app/${slug(name)}`;
    if (kind === 'Form') {
      const local = window.cur_frm?.doc?.__islocal && detail === window.cur_frm.doc.name;
      return `/app/${slug(name)}/${local ? 'new' : encodeURIComponent(detail)}`;
    }
    if (kind === 'Tree') return `/app/${slug(name)}/view/tree`;
    if (kind === 'List') return `/app/${slug(name)}${detail && detail !== 'List' ? `/view/${slug(detail)}` : ''}`;
    if (kind === 'query-report') return `/app/query-report/${encodeURIComponent(name)}`;
    throw new Error(`Edge route type ${kind} has no oracle mapping`);
  });
}

export async function setDeskTheme(page, theme) {
  // Set the document's mode as well as its effective theme. Frappe's own
  // media-change listener recomputes the effective theme from the mode.
  await page.evaluate(async (value) => {
    document.documentElement.setAttribute('data-theme-mode', value);
    window.frappe.ui.set_theme(value);
    await document.fonts.ready;
  }, theme);
  await page.locator(`html[data-theme-mode="${theme}"][data-theme="${theme}"]`).waitFor();
}

const homeError = /Invalid expression set in filter[\s:\p{P}]*account\b/iu;
const deskDialogs = '.modal.show:visible, .msgprint:visible';

export async function assertDeskRendered(page) {
  const dialogs = page.locator(deskDialogs);
  if (await dialogs.count()) {
    const knownHomeError = await deskRoute(page) === '/app/home' && await dialogs.filter({ hasText: homeError }).count();
    const detail = knownHomeError ? ': Invalid expression set in filter account' : '';
    const heading = ((await dialogs.first().locator('xpath=ancestor-or-self::*[contains(@class, "modal")][1]')
      .locator('.modal-title').first().textContent({ timeout: 400 }).catch(() => '')) || '').trim();
    const kind = ['Error', 'Server Error', 'Message', 'Validation Error'].includes(heading) ? ` (${heading})` : '';
    throw new Error(`Edge displayed a Desk dialog over the reference surface${kind}${detail}`);
  }
}

// Compare and sample the Home shell after acknowledging this one upstream widget
// error. Cold Home data timing still requires intact Home.
export async function openHomeShell(page, baseUrl) {
  try {
    await openCaptureRoute(page, baseUrl, '/app/home');
    return {};
  } catch (error) {
    const modal = page.locator('.modal.show:visible').filter({ hasText: homeError });
    const home = await deskRoute(page).catch(() => null);
    if (home !== '/app/home' || await modal.count() !== 1) throw error;
    // This is the same stock Desk dialog dismissal the close control dispatches.
    await page.evaluate(() => {
      if (typeof window.frappe?.hide_msgprint !== 'function') throw new Error('Edge cannot dismiss this Desk message');
      window.frappe.hide_msgprint();
    });
    await modal.waitFor({ state: 'hidden', timeout: 5000 });
    await assertDeskRendered(page);
    await page.locator('.standard-sidebar-item:visible').first().waitFor({ timeout: 10000 });
    await assertDeskRendered(page);
    return { home_widget_error: 'Invalid expression set in filter account' };
  }
}

export async function dismissIdleHomeDialog(page) {
  if (await deskRoute(page) !== '/app/home') throw new Error('Edge idle probe requires the Home workspace');
  await page.locator('.standard-sidebar-item:visible').first().waitFor({ timeout: 10000 });
  const modal = page.locator('.modal:visible').filter({ hasText: homeError });
  let dismissed = 0;
  // A second Home widget can report the same error after the first is closed.
  for (; dismissed < 4; dismissed += 1) {
    const shown = await modal.first().waitFor({ timeout: 1200 }).then(() => true, (error) => {
      if (error.name !== 'TimeoutError') throw error;
      return false;
    });
    if (!shown) break;
    const close = modal.first().locator('button.close:visible, button.btn-modal-close:visible, button[data-dismiss="modal"]:visible, button[data-bs-dismiss="modal"]:visible').first();
    if (await close.count()) await close.click({ timeout: 3000 });
    else await page.evaluate(() => window.frappe.hide_msgprint());
    await page.waitForTimeout(350); // Desk fades out the dismissed dialog.
  }
  await assertDeskRendered(page);
  if (await modal.count()) throw new Error('Edge Home widget dialog still visible');
  return dismissed ? { home_widget_error: 'Invalid expression set in filter account', home_dialogs_dismissed: dismissed } : {};
}

export async function openCaptureRoute(page, baseUrl, route) {
  const report = route.startsWith('/app/query-report/');
  const reportUrl = new URL(route, baseUrl);
  const reportName = report ? decodeURIComponent(reportUrl.pathname.split('/').at(-1)) : '';
  const fields = ['company', 'from_date', 'to_date'];
  const filters = Object.fromEntries(fields.map((field) => [field, reportUrl.searchParams.get(field)]));
  const reportRun = report ? page.waitForResponse((response) => {
    const url = new URL(response.url());
    if (!url.pathname.endsWith('/frappe.desk.query_report.run')) return false;
    const query = new URLSearchParams(response.request().postData() || url.search);
    if (query.get('report_name') !== reportName) return false;
    try {
      const actual = JSON.parse(query.get('filters'));
      return actual && Object.entries(filters).every(([key, value]) => actual[key] === value);
    } catch {
      return false;
    }
  }, { timeout: 60000 }) : null;
  const [run] = await Promise.all([reportRun, openDesk(page, baseUrl, route)]);
  if (report) {
    if (!run.ok()) throw new Error(`calibration report returned HTTP ${run.status()}`);
    const body = await run.json();
    if (body.exc || !Array.isArray(body.message?.result) || !body.message.result.length || body.message.prepared_report) {
      throw new Error('Edge General Ledger did not return populated synchronous report rows');
    }
    await page.locator('.dt-row:not(.dt-row-header):visible').first().waitFor({ timeout: 15000 });
    await page.waitForFunction((expected) => {
      const actual = window.frappe?.query_report?.get_filter_values?.();
      return actual && Object.entries(expected).every(([key, value]) => actual[key] === value);
    }, filters, { timeout: 5000 });
  } else if (route === '/app/sales-invoice') {
    await page.locator('.list-row a[data-doctype="Sales Invoice"]:visible').first().waitFor({ timeout: 25000 });
  } else if (route.endsWith('/new')) {
    await page.locator('.form-layout:visible .frappe-control:visible').first().waitFor({ timeout: 20000 });
    await page.evaluate(() => frappe.after_ajax());
  } else if (route.startsWith('/app/sales-invoice/')) {
    await page.locator('.form-layout:visible').first().waitFor({ timeout: 20000 });
    // render_complete is dispatched before the serial refresh hooks finish.
    // Waiting for is_onload to clear keeps currency labels and client visibility
    // rules in the evidence, even when Desk takes longer to load.
    const document = decodeURIComponent(reportUrl.pathname.split('/').at(-1));
    await page.waitForFunction((name) => {
      const form = window.cur_frm;
      return form?.doc?.name === name && form.cscript?.is_onload === false;
    }, document, { timeout: 15000 });
    await page.evaluate(() => frappe.after_ajax());
  } else if (route === '/app/account/view/tree') {
    await page.locator('.tree-node:visible').first().waitFor({ timeout: 10000 });
  } else {
    await page.locator('.standard-sidebar-item:visible').first().waitFor({ timeout: 10000 });
    if (route === '/app/home') {
      const displayedData = async () => {
        await page.getByText('Sales Invoiced', { exact: true }).first().waitFor({ timeout: 15000 });
        await page.getByText('Loading...', { exact: true }).first().waitFor({ state: 'hidden', timeout: 15000 });
      };
      await Promise.race([
        displayedData(),
        page.locator(deskDialogs).first().waitFor({ timeout: 30000 }),
      ]);
    }
  }
  await assertDeskRendered(page);
}
