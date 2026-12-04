#!/usr/bin/env node
/* Web Desk oracle capture for the verification kernel. */
import fs from 'node:fs/promises';
import path from 'node:path';
import { assertDeskRendered, authenticate, connectEdge, deskRoute, openCaptureRoute, openHomeShell, serializeDeskReads, setDeskTheme, verifiedStorage } from './desk_session.mjs';

function arg(name, fallback = '') {
  const index = process.argv.indexOf(`--${name}`);
  return index >= 0 ? process.argv[index + 1] : fallback;
}
const baseUrl = arg('base-url', 'http://127.0.0.1:18087').replace(/\/$/, '');
const route = arg('route', '/app');
const fixedInvoicePage = process.argv.includes('--fixed-invoice-page');
const formValues = process.argv.includes('--form-values');
const itemCurrency = process.argv.includes('--item-currency');
const reportValues = process.argv.includes('--report-values');
const width = Number(arg('width', '1180'));
const height = Number(arg('height', '760'));
const theme = arg('theme', 'light');
const outFile = path.resolve(arg('out'));
const browserChannel = arg('browser', 'msedge');

async function main() {
  await fs.mkdir(path.dirname(outFile), { recursive: true });
  const screenshotPath = outFile.replace(/\.json$/i, '.png');
  const browser = await connectEdge(undefined, browserChannel);
  let context;
  try {
    context = await browser.newContext({
      storageState: verifiedStorage(baseUrl),
      viewport: { width, height },
      deviceScaleFactor: 1,
      locale: 'en-US',
      timezoneId: 'UTC',
      reducedMotion: 'reduce',
      colorScheme: theme === 'dark' ? 'dark' : 'light',
    });
    const page = await context.newPage();
    await authenticate(context, baseUrl);
    await serializeDeskReads(context, baseUrl, { fixedInvoicePage });
    const invoiceResponse = fixedInvoicePage ? page.waitForResponse((response) =>
      new URL(response.url()).pathname.endsWith('/frappe.desk.reportview.get'), { timeout: 20000 }) : null;
    const [invoicePage, homeEvidence] = await Promise.all([
      invoiceResponse,
      route === '/app/home' ? openHomeShell(page, baseUrl) : openCaptureRoute(page, baseUrl, route),
    ]);
    if (invoicePage) {
      const body = await invoicePage.json();
      const rows = body.message?.values;
      if (!invoicePage.ok() || body.exc || !Array.isArray(rows) || !rows.length || rows.length > 20) {
        throw new Error('Edge did not return a populated fixed Sales Invoice page');
      }
      // Locator readiness must include all returned rows, not the first skeleton or stale row.
      await page.waitForFunction((count) => document.querySelectorAll(
        '.list-row a[data-doctype="Sales Invoice"][href*="/sales-invoice/"]').length === count, rows.length);
    }
    await setDeskTheme(page, theme);
    await assertDeskRendered(page);
    await page.screenshot({ path: screenshotPath, fullPage: false, animations: 'disabled' });
    await assertDeskRendered(page);
    const dom = await page.evaluate(({ fixedInvoicePage, formValues, itemCurrency }) => {
      const clean = (value) => String(value || '').replace(/\s+/g, ' ').trim();
      const breadcrumb = [...document.querySelectorAll('.navbar-breadcrumbs .es-breadcrumbs__item')]
        .map((element) => clean(element.innerText || element.getAttribute('aria-label'))).filter(Boolean);
      const listValues = [...document.querySelectorAll('.list-row .list-row-col, .list-row-container .list-row-col')]
        .map((element) => clean(element.innerText)).filter(Boolean);
      const reportValues = [...document.querySelectorAll(
        '.report-wrapper td, .datatable td, .datatable .dt-row:not(.dt-row-header) .dt-cell__content'
      )]
        .map((element) => clean(element.innerText)).filter(Boolean);
      const controlValues = [...document.querySelectorAll('.form-control, input, select, textarea')]
        .filter((element) => {
          const rect = element.getBoundingClientRect();
          return rect.width > 0 && rect.height > 0;
        })
        .map((element) => clean(element.value || element.selectedOptions?.[0]?.textContent || element.getAttribute('placeholder')))
        .filter(Boolean);
      const labels = [...document.querySelectorAll('.form-column .control-label, label.control-label')]
        .map((element) => clean(element.innerText)).filter(Boolean);
      const invoiceRows = () => {
        const links = [...document.querySelectorAll(
          '.list-row a[data-doctype="Sales Invoice"][href*="/sales-invoice/"]'
        )];
        const seen = new Set();
        return links.flatMap((link) => {
          const row = link.closest('.list-row');
          if (seen.has(row)) return [];
          seen.add(row);
          const invoice = decodeURIComponent(new URL(link.href).pathname.split('/').at(-1));
          const cells = [...row.querySelectorAll('.list-row-col')]
            .filter((cell) => cell.getClientRects().length > 0).map((cell) => clean(cell.innerText));
          return [JSON.stringify([invoice, ...cells])];
        });
      };
      const fields = () => {
        const form = document.querySelector('.form-layout');
        if (!form) return [];
        return [...form.querySelectorAll('.frappe-control[data-fieldname]')].flatMap((field) => {
          const label = clean(field.querySelector('.control-label, .label-area')?.innerText);
          if (!label || ['Button', 'Table', 'HTML', 'Heading'].includes(field.dataset.fieldtype)) return [];
          const control = [...field.querySelectorAll('input, textarea, select, .control-value')].find((candidate) => {
            const rect = candidate.getBoundingClientRect();
            return rect.width > 0 && rect.height > 0 &&
              rect.left >= 0 && rect.left < innerWidth && rect.top >= 0 && rect.top < innerHeight &&
              candidate.closest('.frappe-control') === field &&
              getComputedStyle(candidate).visibility === 'visible';
          });
          if (!control) return [];
          const value = control.type === 'checkbox'
            ? (control.checked || control.classList.contains('disabled-selected') ? '1' : '0')
            : (control.value ?? control.innerText);
          return [[label, clean(value)]];
        }).sort(([a, av], [b, bv]) => a === b ? (av < bv ? -1 : av > bv ? 1 : 0) : (a < b ? -1 : 1))
          .map((field) => JSON.stringify(field));
      };
      const itemCurrencyValues = () => {
        const row = window.cur_frm?.fields_dict.items?.grid?.grid_rows[0]?.row?.[0];
        return ['rate', 'amount'].map((field) => {
          const cell = row?.querySelector(`[data-fieldname="${field}"]`);
          const rect = cell?.getBoundingClientRect();
          return rect && rect.width > 0 && rect.height > 0 &&
            rect.left >= 0 && rect.left < innerWidth && rect.top >= 0 && rect.top < innerHeight
            ? clean(cell.innerText) : '';
        });
      };
      const values = itemCurrency ? itemCurrencyValues() : fixedInvoicePage ? invoiceRows() : formValues ? fields() :
        [...new Set([...listValues, ...reportValues, ...labels, ...controlValues])].slice(0, 120);
      const visibleText = clean(document.body.innerText).split(/ (?=[A-Z0-9])/).filter(Boolean).slice(0, 120);
      return {
        title: document.title || clean(document.querySelector('h1')?.innerText),
        breadcrumb,
        values,
        visibleText,
      };
    }, { fixedInvoicePage, formValues, itemCurrency });
    if (reportValues) {
      dom.values = await page.evaluate(async () => {
        const table = frappe.query_report?.datatable;
        const scroll = table?.bodyScrollable;
        const count = table?.datamanager.getRows().length;
        const width = table?.datamanager.getColumns().length - 1;
        if (!scroll || !count || !width) throw new Error('Desk did not render a populated report grid');
        const rows = new Map();
        const painted = () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        const step = Math.max(1, Math.floor(scroll.clientHeight * 0.75));
        try {
          for (let top = 0; ; top += step) {
            scroll.scrollTop = top;
            await painted();
            for (const row of scroll.querySelectorAll('.dt-row:not(.dt-row-header)')) {
              const [number, ...cells] = [...row.querySelectorAll('.dt-cell')];
              const index = Number(number?.innerText.trim());
              if (index > 0 && cells.length === width) {
                rows.set(index, JSON.stringify(cells.map((cell) => cell.innerText.replace(/\s+/g, ' ').trim())));
              }
            }
            if (scroll.scrollTop + scroll.clientHeight >= scroll.scrollHeight - 1) break;
            if (top > scroll.scrollHeight) throw new Error('Desk report viewport did not advance');
          }
        } finally { scroll.scrollTop = 0; }
        return Array.from({ length: count }, (_, offset) => {
          if (!rows.has(offset + 1)) throw new Error('Desk report viewport omitted row ' + (offset + 1));
          return rows.get(offset + 1);
        });
      });
    }
    if (fixedInvoicePage && !dom.values.length) throw new Error('Edge did not expose the rendered Sales Invoice cells');
    if (formValues && !dom.values.length) throw new Error('Edge did not expose the rendered form fields');
    const current = new URL(page.url());
    const output = {
      ...homeEvidence,
      route: await deskRoute(page),
      observed_path: current.pathname,
      width,
      height,
      theme,
      screenshot_path: screenshotPath,
      title: dom.title,
      breadcrumb: dom.breadcrumb,
      visible_text: dom.visibleText,
      values: dom.values,
      content_region: [0, 0, width, height],
    };
    await fs.writeFile(outFile, JSON.stringify(output, null, 2) + '\n');
  } finally {
    try { await context?.close(); } finally { await browser.close(); }
  }
}
main().catch((error) => { console.error(error); process.exit(1); });
