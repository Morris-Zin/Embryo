(function () {
	"use strict";

	function createDebouncer(fn, delay) {
		let timer = null;
		return {
			schedule: function () {
				const args = arguments;
				window.clearTimeout(timer);
				timer = window.setTimeout(function () {
					timer = null;
					fn.apply(null, args);
				}, delay);
			},
			cancel: function () {
				window.clearTimeout(timer);
				timer = null;
			},
		};
	}

	const moneyFormatters = new Map();
	const qtyFormatter = new Intl.NumberFormat(undefined, {
		minimumFractionDigits: 0,
		maximumFractionDigits: 3,
	});
	const SEARCH_RESULT_TTL_MS = 30000;

	function formatMoney(value, precision = 2) {
		const digits = Math.max(0, Number.parseInt(precision, 10) || 0);
		if (!moneyFormatters.has(digits)) {
			moneyFormatters.set(digits, new Intl.NumberFormat(undefined, {
				minimumFractionDigits: digits,
				maximumFractionDigits: digits,
			}));
		}
		return moneyFormatters.get(digits).format(Number(value || 0));
	}

	const floatView = new DataView(new ArrayBuffer(8));

	function floatUlp(x) {
		if (!Number.isFinite(x)) return NaN;
		if (x === 0) return Number.MIN_VALUE;
		floatView.setFloat64(0, Math.abs(x), false);
		const bits = floatView.getBigUint64(0, false);
		const expBits = Number((bits >> 52n) & 0x7ffn);
		return expBits <= 52 ? Number.MIN_VALUE : Math.pow(2, expBits - 1075);
	}

	function cleanZero(value) {
		return value === 0 ? 0 : value;
	}

	function roundExactDecimal(x, ndigits, halfAway) {
		if (!Number.isFinite(x) || x === 0) return 0;
		floatView.setFloat64(0, x, false);
		const bits = floatView.getBigUint64(0, false);
		const neg = (bits >> 63n) !== 0n;
		const expBits = Number((bits >> 52n) & 0x7ffn);
		const fracBits = bits & 0xfffffffffffffn;
		const mantissa = expBits === 0 ? fracBits : (1n << 52n) | fracBits;
		const exp = expBits === 0 ? -1074 : expBits - 1075;
		if (exp >= 0 && ndigits >= 0) return x;
		let num = mantissa;
		let den = 1n;
		if (exp >= 0) num <<= BigInt(exp);
		else den <<= BigInt(-exp);
		if (ndigits >= 0) num *= 10n ** BigInt(ndigits);
		else den *= 10n ** BigInt(-ndigits);
		let q = num / den;
		const twiceRem = (num % den) << 1n;
		if (twiceRem > den || (twiceRem === den && (halfAway || (q & 1n) === 1n))) {
			q += 1n;
		}
		if (q === 0n) return neg ? -0 : 0;
		let mag;
		if (ndigits <= 0) {
			mag = ndigits < 0 ? Number(q.toString() + "0".repeat(-ndigits)) : Number(q);
		} else {
			const digits = q.toString();
			const text = digits.length <= ndigits
				? "0." + "0".repeat(ndigits - digits.length) + digits
				: digits.slice(0, digits.length - ndigits) + "." + digits.slice(digits.length - ndigits);
			mag = Number(text);
		}
		return neg ? -mag : mag;
	}

	function bankersLegacyRounding(value, precision) {
		const scale = Math.pow(10, precision);
		const scaled = value * scale;
		if (!Number.isFinite(scaled)) return value;
		const units = roundExactDecimal(scaled, 8, false);
		const lower = Math.floor(units);
		if (precision && units - lower === 0.5) {
			return cleanZero((lower + 1) / scale);
		}
		return cleanZero(roundExactDecimal(units, 0, false) / scale);
	}

	function bankersRounding(value, precision) {
		const scale = Math.pow(10, precision);
		const scaled = Math.abs(value) * scale;
		if (!Number.isFinite(scaled)) return value;
		let units = roundExactDecimal(scaled, 12, false);
		if (!units) return 0;
		const lower = Math.floor(units);
		const epsilon = Math.pow(2, Math.log(units) / Math.LN2 - 52);
		if (epsilon < 0.5 && Math.abs(units - (lower + 0.5)) < epsilon) {
			units = lower + (lower % 2);
		}
		const result = roundExactDecimal(units, 0, false) / scale;
		return result === 0 ? 0 : (value < 0 ? -result : result);
	}

	function commercialRounding(value, precision) {
		const ulp = floatUlp(value);
		if (ulp >= Math.pow(10, -precision) / 4) {
			return cleanZero(roundExactDecimal(value, precision, true));
		}
		return cleanZero(roundExactDecimal(value + (value < 0 ? -ulp : ulp), precision, false));
	}

	function roundMoney(value, precision, method) {
		const number = Number(value || 0);
		if (!Number.isFinite(number) || !number) return 0;
		if (precision === undefined || precision === null) return number;
		const digits = Math.trunc(Number(precision));
		if (method === "Commercial Rounding") return commercialRounding(number, digits);
		if (method === "Banker's Rounding") return bankersRounding(number, digits);
		return bankersLegacyRounding(number, digits);
	}

	function formatQty(value) {
		return qtyFormatter.format(Number(value || 0));
	}

	function uuid() {
		if (window.crypto && typeof window.crypto.randomUUID === "function") {
			return window.crypto.randomUUID();
		}
		return "voucher-" + Date.now() + "-" + Math.random().toString(16).slice(2);
	}

	async function requestJson(url, options) {
		const response = await fetch(url, options);
		const data = await response.json().catch(function () {
			return {};
		});
		if (!response.ok) {
			const message = data.message?.error?.message || data.exception || data.message || response.statusText || "Request failed";
			const error = new Error(Array.isArray(message) ? message.join("\n") : message);
			error.status = response.status;
			error.code = data.message?.error?.code || data.error?.code;
			error.retryAfter = response.headers.get("Retry-After");
			error.serverRejected = Boolean(data.exc_type || data.exception || data._server_messages);
			throw error;
		}
		return data.message !== undefined ? data.message : data;
	}

	function apiGet(method, args) {
		const params = new URLSearchParams();
		Object.keys(args || {}).forEach(function (key) {
			if (args[key] !== undefined && args[key] !== null) {
				params.set(key, args[key]);
			}
		});
		return requestJson("/api/method/" + method + "?" + params.toString(), {
			method: "GET",
			credentials: "same-origin",
			headers: { Accept: "application/json" },
		});
	}

	function apiPost(method, args) {
		return requestJson("/api/method/" + method, {
			method: "POST",
			credentials: "same-origin",
			headers: {
				Accept: "application/json",
				"Content-Type": "application/json",
				"X-Frappe-CSRF-Token": window.csrf_token || "",
			},
			body: JSON.stringify(args || {}),
		});
	}

	function option(label, value) {
		const node = document.createElement("option");
		node.value = value;
		node.textContent = label;
		return node;
	}

	function createCounter(config) {
		const mode = config.mode || "sales";
		const els = {
			form: document.getElementById("counter-form"),
			warehouse: document.getElementById("warehouse"),
			targetWarehouse: document.getElementById("target-warehouse"),
			customer: document.getElementById("customer"),
			customerResetHint: document.getElementById("customer-reset-hint"),
			customerSearch: document.getElementById("customer-search"),
			customerMore: document.getElementById("customer-more"),
			paymentMode: document.getElementById("payment-mode"),
			priceList: document.getElementById("price-list"),
			transferMode: document.getElementById("transfer-mode"),
			outgoingStockEntry: document.getElementById("outgoing-stock-entry"),
			search: document.getElementById("item-search"),
			results: document.getElementById("search-results"),
			linesBody: document.getElementById("lines-body"),
			lineCount: document.getElementById("line-count"),
			cashier: document.getElementById("cashier-user"),
			subtotal: document.getElementById("subtotal"),
			totalQty: document.getElementById("total-qty"),
			submit: document.getElementById("submit-print"),
			status: document.getElementById("status"),
			clear: document.getElementById("clear-lines"),
		};

		const state = {
			context: null,
			lines: [],
			searchItems: [],
			activeIndex: -1,
			searchKey: "",
			searchAt: 0,
			searchRequestId: 0,
			searchInputRevision: 0,
			searchCache: new Map(),
			inflightSearches: new Map(),
			clientVoucherId: null,
			submitting: false,
			pending: null,
			correctsClientVoucherId: null,
			customerQuery: "",
			customerRequestId: 0,
			customerNextStart: 0,
			customersHaveMore: false,
		};
		const frozenControls = new Map();
		els.status.setAttribute("role", "status");

		function setStatus(message, kind) {
			els.status.textContent = message || "";
			els.status.dataset.kind = kind || "";
		}

		function printerType() {
			const checked = document.querySelector('input[name="printer_type"]:checked');
			return checked ? checked.value : "voucher";
		}

		function searchWarehouse() {
			return config.searchWarehouse(els);
		}

		function fillSelect(select, rows, labeler, value) {
			if (!select || !rows) return;
			select.innerHTML = "";
			rows.forEach(function (row) {
				select.appendChild(option(labeler(row), row.name));
			});
			if (value) select.value = value;
		}

		function prependBlank(select, label) {
			if (!select) return;
			const blank = option(label, "");
			select.insertBefore(blank, select.firstChild);
			select.value = "";
		}

		function refillCustomers(rows, append) {
			if (!els.customer) return;
			const selected = els.customer.selectedOptions[0];
			if (!append) els.customer.replaceChildren(option("Choose customer", ""));
			const values = new Set(Array.from(els.customer.options, (choice) => choice.value));
			rows.forEach(function (row) {
				if (values.has(row.name)) return;
				const choice = option(row.customer_name || row.name, row.name);
				choice.dataset.defaultCurrency = row.default_currency || "";
				els.customer.appendChild(choice);
				values.add(row.name);
			});
			if (selected?.value && !values.has(selected.value)) {
				els.customer.insertBefore(selected, els.customer.options[1] || null);
			}
			els.customer.value = selected?.value || "";
			if (els.customerMore) els.customerMore.hidden = !state.customersHaveMore;
		}

		async function loadCustomers(start, append) {
			const requestId = ++state.customerRequestId;
			try {
				const result = await apiGet("khitmee_ops.api.search.search_customers", {
					query: state.customerQuery || null,
					start: start,
				});
				if (requestId !== state.customerRequestId) return;
				state.customerNextStart = result.next_start || 0;
				state.customersHaveMore = !!result.has_more;
				refillCustomers(result.customers || [], append);
			} catch (error) {
				if (requestId === state.customerRequestId) setStatus(error.message, "error");
			}
		}

		const customerDebouncer = createDebouncer(function () {
			loadCustomers(0, false);
		}, 250);

		async function loadContext() {
			state.context = await apiGet("khitmee_ops.api.search.get_counter_context", { mode: mode });
			if (els.cashier) els.cashier.textContent = state.context.cashier_user || "";
			if (els.priceList) els.priceList.value = state.context.default_price_list || "";
			fillSelect(
				els.warehouse,
				state.context.warehouses,
				function (row) {
					return row.warehouse_name || row.name;
				},
				state.context.default_warehouse
			);
			fillSelect(
				els.targetWarehouse,
				state.context.warehouses,
				function (row) {
					return row.warehouse_name || row.name;
				},
				""
			);
			prependBlank(els.targetWarehouse, "Choose target warehouse");

			if (mode !== "transfer") {
				if (state.customerRequestId === 0) {
					state.customerNextStart = state.context.customers_next_start || 0;
					state.customersHaveMore = !!state.context.customers_have_more;
					refillCustomers(state.context.customers || [], false);
				}
				fillSelect(
					els.paymentMode,
					state.context.modes_of_payment,
					function (row) {
						return row.name;
					},
					""
				);
				prependBlank(els.paymentMode, "No payment / credit");
			}
		}

		function hideResults() {
			state.searchItems = [];
			state.activeIndex = -1;
			if (els.results.childNodes.length) els.results.replaceChildren();
			if (!els.results.hidden) els.results.hidden = true;
			if (els.search.getAttribute("aria-expanded") !== "false") {
				els.search.setAttribute("aria-expanded", "false");
			}
			if (els.search.hasAttribute("aria-activedescendant")) {
				els.search.removeAttribute("aria-activedescendant");
			}
		}

		function updateResultSelection() {
			Array.prototype.forEach.call(els.results.children, function (li, index) {
				const selected = index === state.activeIndex;
				const selectedText = selected ? "true" : "false";
				if (li.getAttribute("aria-selected") !== selectedText) {
					li.setAttribute("aria-selected", selectedText);
				}
				li.classList.toggle("is-active", selected);
			});
		}

		function renderResults() {
			if (!state.searchItems.length) {
				hideResults();
				return;
			}

			const fragment = document.createDocumentFragment();
			state.searchItems.forEach(function (item, index) {
				const li = document.createElement("li");
				li.id = "search-option-" + index;
				li.dataset.index = index;
				li.setAttribute("role", "option");
				li.setAttribute("aria-selected", index === state.activeIndex ? "true" : "false");
				li.className = "search-option" + (index === state.activeIndex ? " is-active" : "");

				const button = document.createElement("button");
				button.type = "button";
				button.className = "search-option-button";
				button.innerHTML =
					'<span class="search-item-main"><strong></strong><span></span></span>' +
					'<span class="search-item-meta"><span class="qty"></span><span class="rate"></span></span>';
				button.querySelector("strong").textContent = item.item_code;
				button.querySelector(".search-item-main span").textContent = item.item_name || "";
				button.querySelector(".qty").textContent = "Stock " + formatQty(item.actual_qty);
				button.querySelector(".rate").textContent = config.showRates
					? counterMoney(item.rate, activeSaleTerms().ratePrecision) + (item.uom ? " / " + item.uom : "") : "—";
				li.appendChild(button);
				fragment.appendChild(li);
			});
			els.results.replaceChildren(fragment);
			if (els.results.hidden) els.results.hidden = false;
			if (els.search.getAttribute("aria-expanded") !== "true") {
				els.search.setAttribute("aria-expanded", "true");
			}
		}

		function itemSearchContext(term) {
			const warehouse = searchWarehouse();
			const customer = els.customer?.value || "";
			const priceList = els.priceList?.value || state.context?.default_price_list;
			const key = [term, warehouse, priceList, customer, config.showRates ? "rates" : "no-rates"].join("\u001f");
			return { warehouse, customer, priceList, key };
		}

		async function searchItems(options) {
			const term = els.search.value.trim();
			const inputRevision = state.searchInputRevision;
			const { warehouse, customer, priceList, key: searchKey } = itemSearchContext(term);
			if (!term || !warehouse) {
				hideResults();
				return;
			}
			const selectedItemCode = options?.itemCode ||
				(state.searchKey === searchKey ? state.searchItems[state.activeIndex]?.item_code : "");
			const selectionIndex = function (items) {
				if (!selectedItemCode) return items.length ? 0 : -1;
				return items.findIndex(function (item) {
					return item.item_code === selectedItemCode;
				});
			};
			if (state.searchKey === searchKey && state.searchItems.length && Date.now() - state.searchAt < SEARCH_RESULT_TTL_MS) {
				return state.searchItems[selectionIndex(state.searchItems)];
			}
			const useCache = !!(options && options.cache);
			const shouldRender = !options || options.render !== false;
			if (useCache) {
				const cached = state.searchCache.get(searchKey);
				if (cached && Date.now() - cached.at < SEARCH_RESULT_TTL_MS) {
					state.searchCache.delete(searchKey);
					state.searchCache.set(searchKey, cached);
					state.searchKey = searchKey;
					state.searchAt = cached.at;
					state.searchItems = cached.items;
					state.activeIndex = selectionIndex(cached.items);
					if (shouldRender) renderResults();
					return cached.items[state.activeIndex];
				}
			}
			let requestId;
			let requestPromise;
			let flight = state.inflightSearches.get(searchKey);
			if (flight && flight.requestId !== state.searchRequestId) flight = null;
			if (flight) {
				if (!shouldRender) flight.render = false;
				requestId = flight.requestId;
				requestPromise = flight.promise;
			} else {
				requestId = ++state.searchRequestId;
				requestPromise = apiGet("khitmee_ops.api.search.search_items", {
					q: term,
					warehouse: warehouse,
					price_list: priceList,
					customer: customer || null,
					limit: 10,
					include_rates: config.showRates ? 1 : 0,
					include_packing_rates: config.showRates ? 1 : null,
					match_barcode_uom: mode === "sales" ? 1 : null,
				});
				flight = { requestId: requestId, promise: requestPromise, render: shouldRender };
				state.inflightSearches.set(searchKey, flight);
			}
			try {
				const result = await requestPromise;
				if (itemSearchContext(term).key !== searchKey) {
					if (!shouldRender) setStatus("Search context changed. Confirm the item again.", "error");
					return;
				}
				const items = result.items || [];
				const selectedIndex = selectionIndex(items);
				if (selectedItemCode && selectedIndex < 0) {
					els.search.removeAttribute("aria-activedescendant");
					setStatus(selectedItemCode + " is no longer available in the current search results.", "error");
				}
				const isCurrent = requestId === state.searchRequestId &&
					inputRevision === state.searchInputRevision && els.search.value.trim() === term;
				if (!isCurrent) {
					if (shouldRender) return;
					return items[selectedIndex];
				}
				const now = Date.now();
				state.searchKey = searchKey;
				state.searchAt = now;
				state.searchItems = items;
				state.activeIndex = selectedIndex;
				if (useCache && state.searchItems.length) {
					state.searchCache.delete(searchKey);
					state.searchCache.set(searchKey, { at: now, items: state.searchItems });
					if (state.searchCache.size > 100) {
						state.searchCache.delete(state.searchCache.keys().next().value);
					}
				}
				if ((shouldRender && flight.render) || (selectedItemCode && selectedIndex < 0)) renderResults();
				return items[selectedIndex];
			} catch (error) {
				setStatus(error.message, "error");
			} finally {
				const current = state.inflightSearches.get(searchKey);
				if (current && current.promise === requestPromise) state.inflightSearches.delete(searchKey);
			}
		}

		const searchDebouncer = createDebouncer(searchItems, 100);

		async function selectSearchItem(itemCode, confirmation) {
			searchDebouncer.cancel();
			const item = await searchItems({ cache: true, render: false, itemCode: itemCode });
			if (!item) return;
			if (confirmation) {
				if (confirmation.lines === state.lines) {
					addItem(item, confirmation.inputRevision === state.searchInputRevision);
				}
			} else if (state.searchItems.includes(item)) {
				addItem(item);
			}
		}

		function addItem(item, resetSearch = true) {
			if (state.pending || state.submitting) return;
			if (els.customer && !els.customer.value) {
				els.customer.reportValidity();
				return;
			}
			const uom = item.uom || item.stock_uom;
			const existingIndex = state.lines.findIndex(function (line) {
				return line.item_code === item.item_code && line.uom === uom;
			});
			if (existingIndex >= 0) {
				state.lines[existingIndex].qty += 1;
				updateLineRow(els.linesBody.children[existingIndex], state.lines[existingIndex], existingIndex);
			} else {
				const line = {
					item_code: item.item_code,
					item_name: item.item_name,
					uom,
					qty: 1,
					rate: Number(item.rate || 0),
					packing_rates: item.packing_rates,
					actual_qty: Number(item.actual_qty || 0),
				};
				state.lines.push(line);
				els.linesBody.appendChild(createLineRow(line, state.lines.length - 1));
			}
			if (resetSearch) {
				els.search.value = "";
				hideResults();
				els.search.focus();
			}
			renderTotals();
			if (mode === "sales") {
				const row = els.linesBody.children[existingIndex >= 0 ? existingIndex : state.lines.length - 1];
				row.scrollIntoView?.({ block: "nearest", inline: "nearest" });
			}
		}

		function removeLine(index) {
			state.lines.splice(index, 1);
			const row = els.linesBody.children[index];
			if (row) row.remove();
			for (let position = index; position < state.lines.length; position += 1) {
				const remainingRow = els.linesBody.children[position];
				if (!remainingRow) continue;
				// The surviving line keeps its rate and amount. Restore any uncommitted quantity text.
				remainingRow.dataset.index = position;
				const qtyInput = remainingRow.querySelector("input");
				const qtyText = String(state.lines[position].qty);
				if (qtyInput.value !== qtyText) qtyInput.value = qtyText;
			}
			renderTotals();
			els.search.focus();
		}

		function changeQty(index, delta) {
			const line = state.lines[index];
			if (!line) return;
			line.qty = Math.max(0, Number((line.qty + delta).toFixed(3)));
			if (line.qty === 0) {
				removeLine(index);
				return;
			}
			updateLineRow(els.linesBody.children[index], line, index);
			renderTotals();
		}

		function setQty(index, qty) {
			const line = state.lines[index];
			if (!line) return;
			line.qty = Math.max(0, Number(qty) || 0);
			if (line.qty === 0) {
				removeLine(index);
				return;
			}
			updateLineRow(els.linesBody.children[index], line, index);
			renderTotals();
		}

		function activeSaleTerms() {
			const policy = state.context?.sale_terms || {};
			const warehouse = (state.context?.warehouses || []).find(function (row) {
				return row.name === els.warehouse?.value;
			});
			const customerCurrency = els.customer?.selectedOptions?.[0]?.dataset?.defaultCurrency || "";
			const currency = customerCurrency || policy.company_currencies?.[warehouse?.company] || policy.default_currency || "";
			const currencyTerms = policy.currencies?.[currency] || {};
			const precision = function (value) {
				const parsed = Number.parseInt(value, 10);
				return Number.isInteger(parsed) && parsed >= 0 && parsed <= 9 ? parsed : 2;
			};
			return {
				roundingMethod: policy.rounding_method || "Banker's Rounding (legacy)",
				roundedTotalEnabled: policy.rounded_total_enabled === true,
				ratePrecision: precision(currencyTerms.rate_precision),
				amountPrecision: precision(currencyTerms.amount_precision),
				totalPrecision: precision(currencyTerms.total_precision),
				roundedTotalPrecision: precision(currencyTerms.rounded_total_precision),
				smallestCurrencyFractionValue: Number(currencyTerms.smallest_currency_fraction_value || 0),
			};
		}

		function roundedLineRate(line, terms) {
			return roundMoney(line.rate, terms.ratePrecision, terms.roundingMethod);
		}

		function lineTotal(line, terms = activeSaleTerms()) {
			return roundMoney(line.qty * roundedLineRate(line, terms), terms.amountPrecision, terms.roundingMethod);
		}

		function roundedPayableTotal(grandTotal, terms) {
			let adjusted;
			if (terms.smallestCurrencyFractionValue > 0) {
				const fraction = terms.smallestCurrencyFractionValue;
				const half = fraction / 2;
				const remainder = roundMoney(grandTotal % fraction, terms.roundedTotalPrecision, terms.roundingMethod);
				adjusted = remainder > half ? grandTotal + fraction - remainder : grandTotal - remainder;
			} else {
				adjusted = roundMoney(grandTotal, 0, terms.roundingMethod);
			}
			return roundMoney(adjusted, terms.roundedTotalPrecision, terms.roundingMethod);
		}

		function saleTotals(lines) {
			const terms = activeSaleTerms();
			const amounts = lines.map(function (line) {
				return lineTotal(line, terms);
			});
			const grandTotal = roundMoney(
				amounts.reduce(function (sum, amount) {
					return sum + amount;
				}, 0),
				terms.totalPrecision,
				terms.roundingMethod
			);
			return {
				terms,
				amounts,
				grandTotal,
				payableTotal: terms.roundedTotalEnabled ? roundedPayableTotal(grandTotal, terms) : grandTotal,
			};
		}

		function fixedMoney(value, precision, terms = activeSaleTerms()) {
			return roundMoney(value, precision, terms.roundingMethod).toFixed(precision);
		}

		function counterMoney(value, precision) {
			const terms = activeSaleTerms();
			return formatMoney(roundMoney(value, precision, terms.roundingMethod), precision);
		}

		function createLineRow(line, index) {
			const tr = document.createElement("tr");
			const itemCells = mode === "sales"
				? "<td class='line-number'></td><td><strong></strong></td><td class='line-item'><span></span></td>"
				: "<td class='line-item'><strong></strong><span></span></td>";
			tr.innerHTML =
				itemCells +
				"<td class='line-qty'><div class='qty-stepper'>" +
				"<button type='button' data-action='dec' aria-label='Decrease quantity'>−</button>" +
				"<input inputmode='decimal' data-action='qty' aria-label='Quantity' />" +
				"<button type='button' data-action='inc' aria-label='Increase quantity'>+</button>" +
				"</div></td>" +
				"<td class='line-uom'></td>" +
				"<td class='line-rate numeric'></td>" +
				"<td class='line-amount numeric'></td>" +
				"<td class='line-actions'><button type='button' class='icon-button' data-action='remove' aria-label='Remove line'>×</button></td>";
			updateLineRow(tr, line, index);
			return tr;
		}

		function updateLineRow(tr, line, index) {
			if (!tr) return;
			if (line.packing_rates) {
				const price = line.packing_rates.find(function (price) {
					return !price.packing_unit || line.qty % price.packing_unit === 0;
				});
				line.rate = Number(price?.rate ?? 0);
			}
			tr.dataset.index = index;
			const itemCode = tr.querySelector("strong");
			const itemName = tr.querySelector(".line-item span");
			const qtyInput = tr.querySelector("input");
			const uom = tr.querySelector(".line-uom");
			const rate = tr.querySelector(".line-rate");
			const amount = tr.querySelector(".line-amount");
			const qtyText = String(line.qty);
			const uomText = line.uom || "";
			const terms = activeSaleTerms();
			const rateText = config.showRates ? counterMoney(roundedLineRate(line, terms), terms.ratePrecision) : "—";
			const amountText = config.showRates ? counterMoney(lineTotal(line, terms), terms.amountPrecision) : "—";
			if (itemCode.textContent !== line.item_code) itemCode.textContent = line.item_code;
			if (itemName.textContent !== (line.item_name || "")) itemName.textContent = line.item_name || "";
			if (qtyInput.value !== qtyText) qtyInput.value = qtyText;
			if (uom.textContent !== uomText) uom.textContent = uomText;
			if (rate.textContent !== rateText) rate.textContent = rateText;
			if (amount.textContent !== amountText) amount.textContent = amountText;
		}

		function renderLines() {
			if (!state.lines.length) {
				els.linesBody.replaceChildren();
				renderTotals();
				return;
			}
			while (els.linesBody.children.length > state.lines.length) {
				els.linesBody.lastElementChild.remove();
			}
			state.lines.forEach(function (line, index) {
				const existing = els.linesBody.children[index];
				if (existing) {
					updateLineRow(existing, line, index);
				} else {
					els.linesBody.appendChild(createLineRow(line, index));
				}
			});
			renderTotals();
		}

		function renderTotals() {
			let totalQty = 0;
			state.lines.forEach(function (line) {
				totalQty += line.qty;
			});
			const totals = saleTotals(state.lines);
			if (els.lineCount) els.lineCount.textContent = String(state.lines.length);
			els.totalQty.textContent = formatQty(totalQty);
			els.subtotal.textContent = config.showRates
				? counterMoney(
					totals.payableTotal,
					totals.terms.roundedTotalEnabled ? totals.terms.roundedTotalPrecision : totals.terms.totalPrecision
				)
				: formatQty(totalQty);
			if (els.customer) {
				const hasLines = state.lines.length > 0;
				els.customer.toggleAttribute("disabled", hasLines || Boolean(state.pending));
				els.customerResetHint?.toggleAttribute("hidden", !hasLines);
			}
			els.submit.disabled = (!state.lines.length && !state.pending) || state.submitting;
		}

		function resetLines() {
			state.lines = [];
			state.clientVoucherId = null;
			state.correctsClientVoucherId = null;
			renderLines();
		}

		function postingStorageKey() {
			return "khitmee.counter.sale." + state.context.cashier_user;
		}

		function selectValue(select, value, meta) {
			if (!select) return;
			const target = value || "";
			if (target && select.options) {
				const existing = Array.from(select.options).find(function (choice) {
					return choice.value === target;
				});
				if (!existing) {
					const choice = option(meta?.label || target, target);
					if (meta && Object.prototype.hasOwnProperty.call(meta, "default_currency")) {
						choice.dataset.defaultCurrency = meta.default_currency || "";
					}
					select.appendChild(choice);
				} else if (meta?.default_currency && !existing.dataset.defaultCurrency) {
					existing.dataset.defaultCurrency = meta.default_currency;
				}
			}
			select.value = target;
		}

		function captureRestoreSnapshot() {
			const selectedCustomer = els.customer?.selectedOptions?.[0] ||
				(els.customer?.value ? { value: els.customer.value, textContent: els.customer.value, dataset: {} } : null);
			return {
				lines: state.lines.map(function (line) {
					return {
						item_code: line.item_code,
						item_name: line.item_name,
						uom: line.uom,
						qty: line.qty,
						rate: line.rate,
						packing_rates: line.packing_rates,
						actual_qty: line.actual_qty,
					};
				}),
				customer: selectedCustomer && selectedCustomer.value
					? {
						value: selectedCustomer.value,
						label: selectedCustomer.textContent || selectedCustomer.value,
						default_currency: selectedCustomer.dataset?.defaultCurrency || "",
					}
					: null,
			};
		}

		function restorePendingSale(pendingRecord) {
			const payload = pendingRecord?.payload;
			if (!payload) {
				renderLines();
				return;
			}
			const snapshot = pendingRecord.snapshot;
			if (payload.warehouse) selectValue(els.warehouse, payload.warehouse);
			if (payload.customer) selectValue(els.customer, payload.customer, snapshot?.customer);
			if (payload.price_list && els.priceList) els.priceList.value = payload.price_list;
			if (els.paymentMode && Object.prototype.hasOwnProperty.call(payload, "payment_mode")) {
				selectValue(els.paymentMode, payload.payment_mode || "");
			}
			if (payload.printer_type && document.querySelectorAll) {
				document.querySelectorAll('input[name="printer_type"]').forEach(function (radio) {
					radio.checked = radio.value === payload.printer_type;
				});
			}
			state.correctsClientVoucherId = payload.corrects_client_voucher_id || null;
			const sourceLines = Array.isArray(snapshot?.lines)
				? snapshot.lines
				: (Array.isArray(payload.items) ? payload.items : []);
			state.lines = sourceLines.map(function (item) {
				return {
					item_code: item.item_code,
					item_name: item.item_name || "",
					uom: item.uom,
					qty: Number(item.qty || 0),
					rate: Number(item.rate || 0),
					packing_rates: item.packing_rates,
					actual_qty: Number(item.actual_qty || 0),
				};
			});
			renderLines();
		}

		function rememberPosting(pending) {
			try {
				if (pending) sessionStorage.setItem(postingStorageKey(), JSON.stringify(pending));
				else sessionStorage.removeItem(postingStorageKey());
			} catch (error) {
				if (pending) throw new Error("This browser cannot retain the sale ID. Enable session storage before submitting.");
			}
			state.pending = pending;
			updatePostingControls();
		}

		function forgetDefinitiveRejection(error) {
			const conflict = error.status === 409 && error.code === "idempotency_conflict";
			const serverRejected = error.serverRejected && [400, 403, 417, 422].includes(error.status);
			if (conflict) state.clientVoucherId = null;
			if (state.pending && (serverRejected || conflict)) rememberPosting(null);
		}

		function updatePostingControls() {
			if (state.pending || state.submitting) {
				for (const control of els.form.querySelectorAll("input, select, button")) {
					if (control === els.submit || frozenControls.has(control)) continue;
					frozenControls.set(control, control.disabled);
					control.disabled = true;
				}
			} else {
				for (const [control, disabled] of frozenControls) control.disabled = disabled;
				frozenControls.clear();
			}
		}

		async function lookupPosting() {
			for (let attempt = 0; ; attempt += 1) {
				try {
					return await apiGet("khitmee_ops.api.vouchers.get_sale_status", {
						client_voucher_id: state.pending.payload.client_voucher_id,
					});
				} catch (error) {
					const transient = !error.status || error.status === 408 || error.status === 429 || error.status >= 500;
					if (!transient) throw error;
					if (attempt === 3) throw new Error("Sale status is unavailable. Press Submit to check this sale again.");
					const header = error.retryAfter || "";
					const retryAfter = /^\d+$/.test(header) ? Number(header) * 1000 : Date.parse(header) - Date.now();
					const delay = Math.min(2147483647, Math.max(1000 * 2 ** attempt, retryAfter || 0));
					setStatus("Checking the previous sale again. Wait before taking payment or releasing goods.", "busy");
					await new Promise(function (resolve) { window.setTimeout(resolve, delay); });
				}
			}
		}

		async function resumePosting() {
			try {
				return await lookupPosting();
			} catch (error) {
				if (error.status !== 404 || error.code !== "not_found" || state.pending.accepted) throw error;
				try {
					return await apiPost(config.submitEndpoint, state.pending.payload);
				} catch (postError) {
					forgetDefinitiveRejection(postError);
					throw postError;
				}
			}
		}

		async function waitForPosting(result) {
			for (;;) {
				if (result.client_voucher_id !== state.pending.payload.client_voucher_id) {
					throw new Error("Could not match the sale status to this request. Check the posting status.");
				}
				if (result.status !== "pending" && result.status !== "posting") break;
				if (!state.pending.accepted) rememberPosting({ ...state.pending, accepted: true });
				setStatus("Accepted — posting (" + result.pending_age_seconds + " s). Wait before taking payment or releasing goods.", "busy");
				await new Promise(function (resolve) { window.setTimeout(resolve, 1000); });
				result = await lookupPosting();
			}
			if (result.status === "failed") {
				state.correctsClientVoucherId = state.pending.payload.client_voucher_id;
				state.clientVoucherId = null;
				rememberPosting(null);
				throw new Error(result.error.message);
			}
			if (result.status === "needs_review") {
				throw new Error(result.error.message);
			}
			if (result.status !== "posted" || result.receipt?.voucher_no !== result.voucher_no) {
				throw new Error("Could not confirm a committed sale. Check the posting status.");
			}
			const receipt = result.receipt;
			const originalPrinterType = state.pending.payload.printer_type;
			if (originalPrinterType && receipt.receipt_payload && typeof receipt.receipt_payload === "object") {
				receipt.receipt_payload = { ...receipt.receipt_payload, printer_type: originalPrinterType };
			}
			return receipt;
		}

		function validateForm() {
			if (!state.lines.length) {
				throw new Error("Add at least one item before submitting.");
			}
			const activeQty = document.activeElement;
			if (activeQty?.matches('input[data-action="qty"]') && els.linesBody.contains(activeQty)) {
				const qty = Number(activeQty.value);
				if (!Number.isFinite(qty) || qty <= 0) {
					throw new Error("Enter a quantity greater than zero.");
				}
				setQty(Number(activeQty.closest("tr").dataset.index), qty);
			}
			return config.validate(els);
		}

		async function submit() {
			if (!state.context || state.submitting) return;
			let postedVoucher;
			let completed = false;
			try {
				const isResume = Boolean(state.pending);
				const extra = isResume ? null : validateForm();
				state.submitting = true;
				els.submit.disabled = true;
				searchDebouncer.cancel();
				state.searchRequestId += 1;
				hideResults();
				updatePostingControls();
				setStatus("Submitting voucher…", "busy");

				const payload = Object.assign(
					{
						client_voucher_id: isResume ? state.pending.payload.client_voucher_id : (state.clientVoucherId ??= uuid()),
						printer_type: printerType(),
						items: state.lines.map(function (line) {
							const item = {
								item_code: line.item_code,
								qty: line.qty,
								uom: line.uom,
							};
							if (config.showRates) item.rate = line.rate;
							return item;
						}),
					},
					extra
				);

				if (!isResume && mode === "sales" && state.context.background_sales_enabled && state.lines.length >= 100) {
					const totals = saleTotals(state.lines);
					payload.displayed_terms = {
						rates: state.lines.map(function (line) {
							return fixedMoney(roundedLineRate(line, totals.terms), totals.terms.ratePrecision, totals.terms);
						}),
						amounts: totals.amounts.map(function (amount) {
							return fixedMoney(amount, totals.terms.amountPrecision, totals.terms);
						}),
						total: fixedMoney(
							totals.payableTotal,
							totals.terms.roundedTotalEnabled ? totals.terms.roundedTotalPrecision : totals.terms.totalPrecision,
							totals.terms
						),
					};
					if (state.correctsClientVoucherId) payload.corrects_client_voucher_id = state.correctsClientVoucherId;
					rememberPosting({ payload, accepted: false, snapshot: captureRestoreSnapshot() });
				}
				let result;
				if (isResume) {
					result = await resumePosting();
				} else {
					try {
						result = await apiPost(config.submitEndpoint, payload);
					} catch (error) {
						// Only a definitive rejection of the original POST permits editing a new attempt.
						forgetDefinitiveRejection(error);
						if (!state.pending && mode === "sales" && error.status === 409 && error.code === "needs_review") {
							rememberPosting({ payload, accepted: false, snapshot: captureRestoreSnapshot() });
						}
						throw error;
					}
				}
				if (state.pending && result.status) result = await waitForPosting(result);
				if (!result.voucher_no || !result.receipt_payload) throw new Error("Could not confirm a committed voucher.");
				postedVoucher = result.voucher_no;
				setStatus("Submitted " + result.voucher_no + ". Printing…", "busy");
				const printResult = await window.KhitmeePrintBridge.printReceipt(
					result.receipt_payload,
					state.context.print_token,
					state.context.print_endpoint
				);
				let printNote;
				if (printResult.dry_run) {
					printNote = " — print companion dry-run (nothing printed).";
				} else if (printResult.transport === "companion") {
					printNote = " and sent to printer.";
				} else if (printResult.transport === "browser") {
					printNote = " — browser print fallback opened.";
				} else {
					printNote = " — print status unclear; use the Reprint via Browser button.";
				}
				setStatus("Submitted " + result.voucher_no + printNote, "success");
				if (state.pending) rememberPosting(null);
				resetLines();
				completed = true;
			} catch (error) {
				setStatus(postedVoucher ? "Voucher " + postedVoucher + " posted. Printing failed. Press Submit to retry printing." : error.message, "error");
			} finally {
				state.submitting = false;
				updatePostingControls();
				renderTotals();
				if (completed) {
					const printDialog = document.getElementById("print-fallback-dialog");
					if (printDialog?.open) {
						printDialog.addEventListener("close", function () { els.search.focus(); }, { once: true });
					} else {
						els.search.focus();
					}
				}
			}
		}

		els.results.addEventListener("click", function (event) {
			const button = event.target.closest(".search-option-button");
			if (!button || !els.results.contains(button)) return;
			const li = button.closest(".search-option");
			const item = state.searchItems[Number(li.dataset.index)];
			if (item) selectSearchItem(item.item_code);
		});
		els.search.addEventListener("input", function () {
			state.searchInputRevision += 1;
			// Any typed change invalidates the currently displayed results immediately;
			// a fresh debounced search repopulates them.
			state.searchKey = "";
			state.searchAt = 0;
			state.searchItems = [];
			state.activeIndex = -1;
			hideResults();
			searchDebouncer.schedule();
		});
		els.search.addEventListener("keydown", function (event) {
			if (event.key === "ArrowDown" || event.key === "ArrowUp") {
				if (!state.searchItems.length) return;
				event.preventDefault();
				const delta = event.key === "ArrowDown" ? 1 : -1;
				state.activeIndex = (state.activeIndex + delta + state.searchItems.length) % state.searchItems.length;
				els.search.setAttribute("aria-activedescendant", "search-option-" + state.activeIndex);
				updateResultSelection();
			} else if (event.key === "Enter") {
				event.preventDefault();
				if (event.repeat) return;
				// Hardware scanners type and hit Enter faster than the debounce; cancel
				// any pending search and resolve the current input, reusing only a bounded fresh scan cache entry.
				selectSearchItem(undefined, {
					inputRevision: state.searchInputRevision,
					lines: state.lines,
				});
			} else if (event.key === "Escape") {
				hideResults();
			}
		});

		if (els.customer) {
			els.customer.addEventListener("change", function () {
				state.searchRequestId += 1;
				hideResults();
				searchDebouncer.schedule();
			});
		}
		if (els.customerSearch) {
			els.customerSearch.addEventListener("input", function () {
				state.customerRequestId += 1;
				state.customerQuery = els.customerSearch.value.trim();
				state.customersHaveMore = false;
				if (els.customerMore) els.customerMore.hidden = true;
				customerDebouncer.schedule();
			});
		}
		if (els.customerMore) {
			els.customerMore.addEventListener("click", function () {
				if (state.customersHaveMore) loadCustomers(state.customerNextStart, true);
			});
		}

		els.linesBody.addEventListener("click", function (event) {
			const button = event.target.closest("button[data-action]");
			if (!button) return;
			const row = button.closest("tr");
			const index = Number(row.dataset.index);
			if (button.dataset.action === "inc") changeQty(index, 1);
			if (button.dataset.action === "dec") changeQty(index, -1);
			if (button.dataset.action === "remove") removeLine(index);
		});
		els.linesBody.addEventListener("change", function (event) {
			if (!event.target.matches('input[data-action="qty"]')) return;
			const row = event.target.closest("tr");
			setQty(Number(row.dataset.index), event.target.value);
		});
		els.form.addEventListener("submit", function (event) {
			event.preventDefault();
			submit();
		});
		els.clear.addEventListener("click", function () {
			if (state.pending || state.submitting) return;
			resetLines();
			els.search.focus();
		});
		document.addEventListener("keydown", function (event) {
			if (event.key === "F2") {
				event.preventDefault();
				els.search.focus();
				els.search.select();
			} else if (event.key === "F9") {
				event.preventDefault();
				submit();
			}
		});
		if (els.transferMode) {
			els.transferMode.addEventListener("change", function () {
				const receive = els.transferMode.value === "receive";
				els.outgoingStockEntry.disabled = !receive;
				els.outgoingStockEntry.required = receive;
			});
		}

		loadContext()
			.then(function () {
				if (mode === "sales") {
					let pending;
					try { pending = sessionStorage.getItem(postingStorageKey()); } catch (error) { pending = null; }
					if (pending) {
						const parsed = JSON.parse(pending);
						restorePendingSale(parsed);
						rememberPosting(parsed);
						submit();
						return;
					}
				}
				renderLines();
				els.search.focus();
				setStatus("Ready. Scan a barcode or press F2 to search.", "success");
			})
			.catch(function (error) {
				setStatus(error.message, "error");
			});
	}

	window.KhitmeeCounterCore = {
		createCounter: createCounter,
		formatMoney: function (value) { return formatMoney(value, 2); },
		formatQty: formatQty,
		roundMoney: roundMoney,
	};
})();
