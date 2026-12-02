import { createRequire } from 'node:module';

const require = createRequire(new URL('../../../perf-suite/browser/package.json', import.meta.url));
export const { chromium } = require('@playwright/test');

export async function authenticate(context, baseUrl) {
  const expectedUser = process.env.KHITMEE_ERP_USER || process.env.ERPNEXT_USERNAME || process.env.KHITMEE_ERP_USERNAME;
  const password = process.env.KHITMEE_ERP_PASS || process.env.ERPNEXT_PASSWORD || process.env.ADMIN_PASSWORD || process.env.KHITMEE_ERP_PASSWORD;
  const options = { timeout: 10000, maxRedirects: 0 };
  const sid = process.env.KHITMEE_VERIFY_SID;
  if (sid) {
    // The verifier mints this credential for an explicit origin.
    if (new URL(process.env.KHITMEE_VERIFY_DESK_URL || process.env.KHITMEE_ERP_URL || 'http://127.0.0.1:18086').origin !== new URL(baseUrl).origin) {
      throw new Error('web oracle SID origin does not match the capture origin');
    }
    await context.addCookies([{ name: 'sid', value: sid, url: baseUrl }]);
  } else {
    if (!expectedUser || !password) throw new Error('web oracle credentials are missing');
    const login = await context.request.post(`${baseUrl}/api/method/login`, {
      ...options,
      form: { usr: expectedUser, pwd: password },
    });
    if (!login.ok()) throw new Error(`web oracle login failed with HTTP ${login.status()}`);
  }
  const response = await context.request.get(`${baseUrl}/api/method/frappe.auth.get_logged_user`, options);
  const activeUser = response.ok() && (await response.json()).message;
  if (!activeUser || activeUser === 'Guest' || (expectedUser && activeUser.toLowerCase() !== expectedUser.toLowerCase())) {
    throw new Error('web oracle did not authenticate the configured user');
  }
}

export async function openDesk(page, baseUrl, route) {
  const expected = new URL(route, baseUrl);
  const deskPath = (url) => decodeURIComponent(url.pathname).replace(/\/$/, '');
  if (expected.origin !== new URL(baseUrl).origin || !/^\/app(?:\/|$)/.test(expected.pathname)) {
    throw new Error('web oracle requires a Desk route on the configured origin');
  }
  const response = await page.goto(expected.href, { waitUntil: 'domcontentloaded', timeout: 20000 });
  if (!response?.ok()) throw new Error(`web oracle Desk returned HTTP ${response?.status()}`);
  await page.locator('.page-head:visible').first().waitFor({ timeout: 10000 });
  const actual = new URL(page.url());
  const expectedPath = deskPath(expected);
  if (actual.origin !== expected.origin || (deskPath(actual) !== expectedPath &&
      !(expectedPath === '/app' && deskPath(actual) === '/app/home'))) {
    throw new Error(`web oracle reached ${actual.pathname} instead of ${expected.pathname}`);
  }
  if (await page.locator('.msgprint:visible').count()) throw new Error('web oracle rendered a Desk error dialog');
}

export async function setDeskTheme(page, theme) {
  // Frappe's theme controller applies data-theme independently of browser colorScheme.
  await page.evaluate((value) => document.documentElement.setAttribute('data-theme', value), theme);
}
