import { createHash } from "node:crypto";
import { once } from "node:events";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";
import { ean13ForIndex, itemCode } from "./counter_bench.mjs";

const DEFAULT_APP_ROOT = fileURLToPath(new URL("../../../apps/khitmee_ops/khitmee_ops/", import.meta.url));
const ASSET_PREFIX = "/assets/khitmee_ops/";
const SEARCH_PREFIX = "/api/method/khitmee_ops.api.search.";
const ASSETS = [
  "css/counter.css",
  "js/counter_core.js",
  "js/print_bridge.js",
  "js/sales_counter.js",
  "js/stock_transfer.js",
  "css/invoice.css",
];
const WAREHOUSES = [
  { name: "Shop 1 - Fixture", warehouse_name: "Shop 1", company: "Counter Fixture" },
  { name: "Shop 2 - Fixture", warehouse_name: "Shop 2", company: "Counter Fixture" },
];
const PRICE_LIST = "Fixture Selling";
const GROUPS = ["Beverage", "Snack", "Household", "Personal Care", "Staple", "Cleaning", "Baby Care", "Frozen"];
const BRANDS = ["Khit Me", "Mekong Fresh", "Angkor Best", "Lotus House", "Sahakum", "Phsar Select"];

function response(body, contentType, cacheControl = "no-store") {
  const bytes = Buffer.from(body);
  return {
    bytes,
    gzip: bytes.length >= 256 ? gzipSync(bytes, { level: 5 }) : null,
    headers: { "Content-Type": contentType, "Cache-Control": cacheControl },
  };
}

function respond(request, outgoing, payload, status = 200) {
  const useGzip = payload.gzip && /\bgzip\b/.test(request.headers["accept-encoding"] || "");
  const body = useGzip ? payload.gzip : payload.bytes;
  const headers = { ...payload.headers, "Content-Length": body.length };
  if (payload.gzip) headers.Vary = "Accept-Encoding";
  if (useGzip) headers["Content-Encoding"] = "gzip";
  outgoing.writeHead(status, headers);
  outgoing.end(body);
}

function jsonResponse(message) {
  return response(JSON.stringify({ message }), "application/json; charset=utf-8");
}

async function loadCounterFiles(appRoot) {
  const templates = await Promise.all(["khitmee_sales", "khitmee_transfer"].map(async (name) => {
    const template = await readFile(path.join(appRoot, "www", `${name}.html`), "utf8");
    return [name, template];
  }));
  const files = ASSETS.filter((asset) => templates.some(([, template]) => template.includes(ASSET_PREFIX + asset)));
  const assets = new Map(await Promise.all(files.map(async (name) => {
    const body = await readFile(path.join(appRoot, "public", name));
    const digest = createHash("sha256").update(body).digest("hex");
    const version = String(parseInt(digest.slice(0, 12), 16));
    const type = name.endsWith(".css") ? "text/css" : "application/javascript";
    return [name, { version, payload: response(body, type, "public, max-age=86400") }];
  })));
  const pages = new Map(templates.map(([name, template]) => {
    const html = template
      .replaceAll(/{{\s*asset_versions\["([^"]+)"\]\s*}}/g, (_, asset) => assets.get(asset).version)
      .replaceAll(/{{\s*csrf_token\s*}}/g, "counter-fixture");
    if (/{[{%#]/.test(html)) throw new Error(`Unsupported template expression in ${name}.html`);
    return [`/${name}`, response(html, "text/html; charset=utf-8")];
  }));
  const digest = createHash("sha256");
  for (const [name, asset] of assets) {
    digest.update(name);
    digest.update(createHash("sha256").update(asset.payload.bytes).digest());
  }
  for (const [name, html] of pages) {
    digest.update(name);
    digest.update(createHash("sha256").update(html.bytes).digest());
  }
  return { assets, pages, assetsSha256: digest.digest("hex") };
}

function makeItemCatalog(count) {
  const exact = new Map();
  const entries = Array.from({ length: count }, (_, index) => {
    const code = itemCode(index);
    const barcode = ean13ForIndex(index);
    const group = GROUPS[index % GROUPS.length];
    const brand = BRANDS[Math.floor(index / GROUPS.length) % BRANDS.length];
    const name = `${brand} ${group} ${code.slice(3)}`;
    const row = {
      item_code: code,
      item_name: name,
      stock_uom: "Nos",
      barcode,
      rate: (105 + (index * 137) % 4800) / 100,
      actual_qty: 100 + (index * 13) % 1000,
    };
    const codeFolded = code.toLowerCase();
    exact.set(codeFolded, row);
    exact.set(barcode, row);
    return { row, codeFolded, nameFolded: name.toLowerCase() };
  });
  return { exact, entries };
}

function searchItems(params, catalog) {
  const term = (params.get("q") || "").trim().toLowerCase();
  if (!term) return { items: [] };
  const limit = Math.min(Math.max(parseInt(params.get("limit"), 10) || 15, 1), 25);
  const match = catalog.exact.get(term);
  const items = match ? [match] : [];
  if (!match) {
    for (const { row, codeFolded, nameFolded } of catalog.entries) {
      if (codeFolded.includes(term) || nameFolded.includes(term) || row.barcode.includes(term)) items.push(row);
      if (items.length === limit) break;
    }
  }
  return { items: params.get("include_rates") === "0" ? items.map((item) => ({ ...item, rate: 0 })) : items };
}

function customerPage(customers, query = "", start = 0, pageLength = 50) {
  const term = query.trim().toLowerCase();
  const matches = term ? customers.filter((row) => row.customer_name.toLowerCase().includes(term)) : customers;
  const rows = matches.slice(start, start + pageLength);
  const nextStart = start + rows.length;
  return { customers: rows, next_start: nextStart, has_more: nextStart < matches.length };
}

/** Serve the checkout's counter pages with synthetic, read-only API data on loopback. */
export async function startCounterFixture({ appRoot = DEFAULT_APP_ROOT, itemCount = 512, customerCount = 60 } = {}) {
  if (![itemCount, customerCount].every((count) => Number.isSafeInteger(count) && count > 0 && count <= 1_000_000)) {
    throw new RangeError("Fixture itemCount and customerCount must be integers between 1 and 1,000,000");
  }
  const { assets, pages, assetsSha256 } = await loadCounterFiles(appRoot);
  const catalog = makeItemCatalog(itemCount);
  const customers = Array.from({ length: customerCount }, (_, index) => {
    const number = String(index + 1).padStart(4, "0");
    return {
      name: `KM-CUST-${number}`,
      customer_name: `Khit Customer ${number}`,
      customer_group: "Retail",
      territory: "Fixture",
      default_currency: "MMK",
    };
  }).sort((left, right) => left.customer_name.localeCompare(right.customer_name, "en"));
  const firstPage = customerPage(customers);
  const commonContext = {
    warehouses: WAREHOUSES,
    default_warehouse: WAREHOUSES[0].name,
    default_company: "Counter Fixture",
    print_endpoint: "/fixture/print-disabled",
    print_token: "",
    shop_name: "Counter Fixture",
  };
  const salesContext = jsonResponse({
    ...commonContext,
    mode: "sales",
    cashier_user: "Fixture Cashier",
    background_sales_enabled: false,
    default_price_list: PRICE_LIST,
    sale_terms: {
      rounding_method: "Banker's Rounding (legacy)",
      rounded_total_enabled: false,
      default_currency: "MMK",
      company_currencies: { "Counter Fixture": "MMK" },
      currencies: {
        MMK: {
          rate_precision: 2,
          amount_precision: 2,
          total_precision: 2,
          rounded_total_precision: 2,
          smallest_currency_fraction_value: null,
        },
      },
    },
    customers: firstPage.customers,
    customers_next_start: firstPage.next_start,
    customers_have_more: firstPage.has_more,
    modes_of_payment: [{ name: "Cash", type: "Cash" }, { name: "Card", type: "Bank" }],
  });
  const transferContext = jsonResponse({ ...commonContext, mode: "transfer" });
  const login = jsonResponse("Counter fixture");
  const unknown = jsonResponse("Route unavailable in the read-only counter fixture");
  const invalidWarehouse = jsonResponse("Unknown counter fixture warehouse");
  const invalidPriceList = jsonResponse("Unknown counter fixture price list");

  const server = createServer((request, outgoing) => {
    const { pathname, searchParams } = new URL(request.url, "http://127.0.0.1");
    if (request.method === "POST" && pathname === "/api/method/login") {
      request.resume();
      return respond(request, outgoing, login);
    }
    if (request.method !== "GET") return respond(request, outgoing, unknown, 405);
    if (pathname === "/favicon.ico") {
      outgoing.writeHead(204, { "Cache-Control": "public, max-age=86400" });
      return outgoing.end();
    }
    if (pages.has(pathname)) return respond(request, outgoing, pages.get(pathname));
    if (pathname.startsWith(ASSET_PREFIX)) {
      const asset = assets.get(pathname.slice(ASSET_PREFIX.length));
      if (asset) return respond(request, outgoing, asset.payload);
    }
    if (pathname === `${SEARCH_PREFIX}get_counter_context`) {
      const context = searchParams.get("mode") === "transfer" ? transferContext : salesContext;
      return respond(request, outgoing, context);
    }
    if (pathname === `${SEARCH_PREFIX}search_items`) {
      if (!WAREHOUSES.some((warehouse) => warehouse.name === searchParams.get("warehouse"))) {
        return respond(request, outgoing, invalidWarehouse, 400);
      }
      if (searchParams.get("include_rates") !== "0" && searchParams.get("price_list") !== PRICE_LIST) {
        return respond(request, outgoing, invalidPriceList, 400);
      }
      return respond(request, outgoing, jsonResponse(searchItems(searchParams, catalog)));
    }
    if (pathname === `${SEARCH_PREFIX}search_customers`) {
      const query = searchParams.get("query") || "";
      const start = Math.max(parseInt(searchParams.get("start"), 10) || 0, 0);
      const pageLength = Math.min(Math.max(parseInt(searchParams.get("page_length"), 10) || 50, 1), 100);
      return respond(request, outgoing, jsonResponse(customerPage(customers, query, start, pageLength)));
    }
    return respond(request, outgoing, unknown, 404);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return {
    baseUrl: `http://127.0.0.1:${server.address().port}`,
    dataset: { itemCount, customerCount },
    assetsSha256,
    close: () => new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve())),
  };
}
