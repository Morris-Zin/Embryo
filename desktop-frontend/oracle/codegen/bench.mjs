import fs from 'node:fs/promises';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { chromium } from '../../tools/oracle/desk_session.mjs';

export const origin = 'http://127.0.0.1:18086';
export const viewport = { width: 1366, height: 768 };
const timeout = 20000;

async function retryLimited(request) {
  for (let attempt = 0; ; attempt++) {
    const response = await request();
    if (response.status() !== 429 || attempt === 6) return response;
    const header = response.headers()['retry-after'];
    const seconds = Number(header);
    const retryMs = header && !Number.isFinite(seconds) ? Date.parse(header) - Date.now() : seconds * 1000;
    await response.dispose();
    if (retryMs > 30000) throw new Error('Desk requested a retry after the capture window');
    await delay(Math.max(retryMs || 0, 500 * 2 ** attempt));
  }
}

function credential(source, key) {
  const line = source.split(/\r?\n/).find((entry) => entry.startsWith(key + '='));
  return line?.slice(key.length + 1).trim().replace(/^(["'])(.*)\1$/, '$2');
}

export async function withDesk(evidence, envFile, run) {
  const storagePath = path.join(evidence, 'storage-state.json');
  const storage = await fs.readFile(storagePath, 'utf8').then(JSON.parse, (error) => {
    if (error.code !== 'ENOENT') throw error;
    return undefined;
  });
  const browser = await chromium.launch({ channel: 'msedge', headless: true });
  try {
    const context = await browser.newContext({
      viewport, deviceScaleFactor: 1, locale: 'en-US', timezoneId: 'UTC',
      reducedMotion: 'reduce', storageState: storage, serviceWorkers: 'block',
    });
    const source = await fs.readFile(envFile, 'utf8');
    const user = credential(source, 'KHITMEE_ERP_USER');
    const password = credential(source, 'KHITMEE_ERP_PASS');
    if (!user || !password) throw new Error('Missing required Desk credentials in the environment file');
    const endpoint = origin + '/api/method/';
    const identity = async () => {
      const response = await retryLimited(() => context.request.get(endpoint + 'frappe.auth.get_logged_user', {
        timeout, maxRedirects: 0,
      }));
      try {
        if (response.status() === 401 || response.status() === 403) return false;
        if (!response.ok()) throw new Error('Desk identity returned HTTP ' + response.status());
        return (await response.json()).message?.toLowerCase() === user.toLowerCase();
      } finally {
        await response.dispose();
      }
    };
    if (!storage || !(await identity())) {
      // Never let a login POST reach Playwright output, tracing or committed evidence.
      const login = await retryLimited(() => context.request.post(endpoint + 'login', {
        timeout, maxRedirects: 0, form: { usr: user, pwd: password },
      }).catch(() => { throw new Error('Desk login transport failed'); }));
      const status = login.status();
      const ok = login.ok();
      await login.dispose();
      if (!ok) throw new Error('Desk login returned HTTP ' + status);
      if (!(await identity())) throw new Error('Desk could not verify the authenticated session');
      await fs.writeFile(storagePath, JSON.stringify(await context.storageState()), { mode: 0o600 });
    }
    let tail = Promise.resolve();
    await context.route((url) => url.origin === origin &&
      /^\/(app|desk|api|files|private\/files)(\/|$)/.test(url.pathname), async (route) => {
      const pending = tail.then(async () => {
        const response = await retryLimited(() => route.fetch({ timeout, maxRedirects: 0 }));
        try { await route.fulfill({ response }); }
        finally { await response.dispose(); }
      });
      tail = pending.catch(() => {});
      try { await pending; }
      catch { await route.abort().catch(() => {}); }
    });
    const page = await context.newPage();
    page.setDefaultTimeout(timeout);
    await run(page);
  } finally {
    await browser.close();
  }
}
