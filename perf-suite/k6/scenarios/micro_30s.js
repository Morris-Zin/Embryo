import { check, sleep } from 'k6';
import { Trend } from 'k6/metrics';
import { getMethod, postMethod } from '../lib/auth.js';
import {
  errorRate,
  errors,
  recordOperation,
  recordOutcome,
  reportDuration,
  reportServerDuration,
  searchDuration,
  searchServerDuration,
  submitDuration,
  submitServerDuration,
} from '../lib/metrics.js';
import { measureCall } from '../lib/latency.js';
import { authenticate, responseOk } from '../lib/workflow.js';

const DURATION = __ENV.DURATION || '30s';
const READ_ONLY = String(__ENV.MICRO_READ_ONLY || '1').toLowerCase() !== '0';
const COMPANY = __ENV.COMPANY || 'Khit Me Distribution';
const WAREHOUSE = __ENV.WAREHOUSE || 'Shop 1 - KMD';
const PRICE_LIST = __ENV.PRICE_LIST || 'Standard Selling';
const FROM_30D = __ENV.REPORT_FROM_DATE || '2026-10-27';
const TO_DATE = __ENV.REPORT_TO_DATE || '2026-11-26';

export const microSearchMs = new Trend('micro_search_ms', true);
export const microContextMs = new Trend('micro_context_ms', true);
export const microGpWarehouseMs = new Trend('micro_gp_warehouse_ms', true);
export const microGpMonthlyMs = new Trend('micro_gp_monthly_ms', true);
export const microGpDetailMs = new Trend('micro_gp_detail_ms', true);
export const microSaleMs = new Trend('micro_sale_ms', true);

const SEARCH_TERMS = [
  'KM-00001',
  'KM-000',
  'Angkor Best',
  'Beverages',
  '8850000000010',
  '\u1019\u101b\u103e\u102d\u101e\u1031\u102c\u1000\u102f\u1014\u103a\u1015\u1005\u1039\u1005\u100a\u103a\u1038',
];

function encodeQuery(params) {
  return Object.entries(params)
    .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(String(v))}`)
    .join('&');
}

const scenarios = {
  micro_search: {
    executor: 'constant-vus',
    vus: Number(__ENV.MICRO_SEARCH_VUS || 1),
    duration: DURATION,
    gracefulStop: '5s',
    exec: 'runSearch',
  },
  micro_reports: {
    executor: 'constant-vus',
    vus: Number(__ENV.MICRO_REPORT_VUS || 1),
    duration: DURATION,
    gracefulStop: '10s',
    exec: 'runReports',
  },
};

if (!READ_ONLY) {
  scenarios.micro_writes = {
    executor: 'constant-vus',
    vus: Number(__ENV.MICRO_WRITE_VUS || 1),
    duration: DURATION,
    gracefulStop: '15s',
    exec: 'runWrites',
  };
}

export const options = {
  noCookiesReset: true,
  summaryTrendStats: ['avg', 'min', 'med', 'p(90)', 'p(95)', 'p(99)', 'max', 'count'],
  scenarios,
  thresholds: {
    http_req_failed: ['rate<0.01'],
    errors: ['count==0'],
  },
};

let searchIdx = 0;
let reportIdx = 0;
let writeIdx = 0;

export function setup() {
  return { session: authenticate() };
}

export function runSearch(data) {
  const auth = data.session;
  const term = SEARCH_TERMS[searchIdx % SEARCH_TERMS.length];
  searchIdx += 1;

  const qs = encodeQuery({ q: term, warehouse: WAREHOUSE, price_list: PRICE_LIST, limit: 15 });
  const measured = measureCall(() =>
    getMethod(auth, `khitmee_ops.api.search.search_items?${qs}`, {
      tags: { endpoint: 'search_items' },
      endpointClass: 'search',
    })
  );
  const ok = responseOk(measured.value);
  recordOperation(measured, searchDuration, searchServerDuration, { endpoint: 'search_items' });
  microSearchMs.add(measured.serverDurationMs);
  recordOutcome(ok);
  check(measured.value, { 'search ok': () => ok });
  sleep(0.05);
}

export function runReports(data) {
  const auth = data.session;
  const kind = reportIdx % 4;
  reportIdx += 1;

  if (kind === 3) {
    const ctxQs = encodeQuery({ warehouse: WAREHOUSE });
    const ctxMeasured = measureCall(() =>
      getMethod(auth, `khitmee_ops.api.search.get_counter_context?${ctxQs}`, {
        tags: { endpoint: 'get_counter_context' },
        endpointClass: 'search',
      })
    );
    const ctxOk = responseOk(ctxMeasured.value);
    microContextMs.add(ctxMeasured.serverDurationMs);
    recordOutcome(ctxOk);
    check(ctxMeasured.value, { 'context ok': () => ctxOk });
    sleep(0.05);
    return;
  }

  let filters;
  let trend;
  let label;
  if (kind === 0) {
    filters = { company: COMPANY, from_date: FROM_30D, to_date: TO_DATE, group_by: 'Warehouse' };
    trend = microGpWarehouseMs;
    label = 'gp_warehouse';
  } else if (kind === 1) {
    filters = { company: COMPANY, from_date: FROM_30D, to_date: TO_DATE, group_by: 'Monthly' };
    trend = microGpMonthlyMs;
    label = 'gp_monthly';
  } else {
    filters = {
      company: COMPANY,
      from_date: FROM_30D,
      to_date: TO_DATE,
      warehouse: WAREHOUSE,
      group_by: 'Invoice',
      invoice_page: 1,
    };
    trend = microGpDetailMs;
    label = 'gp_detail_50';
  }

  const qs = encodeQuery({
    report_name: 'Fast Gross Profit',
    filters: JSON.stringify(filters),
    ignore_prepared_report: 1,
  });
  const measured = measureCall(() =>
    getMethod(auth, `frappe.desk.query_report.run?${qs}`, {
      tags: { endpoint: label, report: 'Fast Gross Profit' },
      endpointClass: 'manager_summary',
      timeout: '30s',
    })
  );
  const ok = responseOk(measured.value);
  recordOperation(measured, reportDuration, reportServerDuration, { report: 'Fast Gross Profit', kind: label });
  trend.add(measured.serverDurationMs);
  recordOutcome(ok);
  check(measured.value, { [`${label} ok`]: () => ok });
  sleep(0.25);
}

export function runWrites(data) {
  const auth = data.session;
  writeIdx += 1;
  const lineCount = writeIdx % 5 === 0 ? 50 : 10;
  const items = [];
  for (let i = 1; i <= lineCount; i += 1) {
    const code = `KM-${String(i).padStart(5, '0')}`;
    items.push({ item_code: code, qty: 1, uom: 'Nos' });
  }
  const cid = `micro30-${__ENV.RUN_ID || 'local'}-${__VU}-${writeIdx}`;
  const measured = measureCall(() =>
    postMethod(
      auth,
      'khitmee_ops.api.vouchers.submit_sale',
      {
        client_voucher_id: cid,
        warehouse: WAREHOUSE,
        customer: __ENV.CUSTOMER || 'Walk-in Customer',
        price_list: PRICE_LIST,
        items: JSON.stringify(items),
        payment_mode: __ENV.PAYMENT_MODE || 'Cash',
        printer_type: 'voucher',
      },
      { tags: { endpoint: 'submit_sale', lines: String(lineCount) }, endpointClass: 'cashier_submit', timeout: '30s' }
    )
  );
  const ok = responseOk(measured.value);
  recordOperation(measured, submitDuration, submitServerDuration, { lines: String(lineCount) });
  microSaleMs.add(measured.serverDurationMs, { lines: String(lineCount) });
  recordOutcome(ok);
  if (!ok) {
    errors.add(1);
    errorRate.add(1);
  }
  sleep(0.2);
}
