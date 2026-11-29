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

	const moneyFormatter = new Intl.NumberFormat(undefined, {
		minimumFractionDigits: 2,
		maximumFractionDigits: 2,
	});
	const qtyFormatter = new Intl.NumberFormat(undefined, {
		minimumFractionDigits: 0,
		maximumFractionDigits: 3,
	});
	const SEARCH_RESULT_TTL_MS = 30000;

	function formatMoney(value) {
		return moneyFormatter.format(Number(value || 0));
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
			const message = data.exception || data.message || response.statusText || "Request failed";
			throw new Error(Array.isArray(message) ? message.join("\n") : message);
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
			customerSearch: document.getElementById("customer-search"),
			customerMore: document.getElementById("customer-more"),
			paymentMode: document.getElementById("payment-mode"),
			priceList: document.getElementById("price-list"),
			transferMode: document.getElementById("transfer-mode"),
			outgoingStockEntry: document.getElementById("outgoing-stock-entry"),
			search: document.getElementById("item-search"),
			results: document.getElementById("search-results"),
			totalsBar: document.querySelector(".totals-bar"),
			linesBody: document.getElementById("lines-body"),
			subtotal: document.getElementById("subtotal"),
			totalQty: document.getElementById("total-qty"),
			submit: document.getElementById("submit-print"),
			status: document.getElementById("status"),
			clear: document.getElementById("clear-lines"),
		};

		const state = {
			context: null,
			lines: [],
			lineIndexByItemCode: new Map(),
			totalQty: 0,
			subtotal: 0,
			searchItems: [],
			activeIndex: -1,
			searchKey: "",
			searchAt: 0,
			searchRequestId: 0,
			searchCache: new Map(),
			inflightSearches: new Map(),
			clientVoucherId: uuid(),
			submitting: false,
			customerQuery: "",
			customerNextStart: 0,
			customersHaveMore: false,
		};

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
			const fragment = document.createDocumentFragment();
			rows.forEach(function (row) {
				fragment.appendChild(option(labeler(row), row.name));
			});
			select.replaceChildren(fragment);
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
			const selected = els.customer.value;
			const fragment = document.createDocumentFragment();
			rows.forEach(function (row) {
				fragment.appendChild(option(row.customer_name || row.name, row.name));
			});
			if (!append) els.customer.replaceChildren(fragment);
			else els.customer.appendChild(fragment);
			if (selected) {
				const selectedExists = Array.prototype.some.call(els.customer.options, function (item) {
					return item.value === selected;
				});
				if (!selectedExists) {
					els.customer.insertBefore(option(selected, selected), els.customer.firstChild);
				}
				els.customer.value = selected;
			}
			if (els.customerMore) els.customerMore.hidden = !state.customersHaveMore;
		}

		async function loadCustomers(query, start, append) {
			const result = await apiGet("khitmee_ops.api.search.search_customers", {
				query: query || null,
				start: start,
			});
			state.customerQuery = query || "";
			state.customerNextStart = result.next_start || 0;
			state.customersHaveMore = !!result.has_more;
			refillCustomers(result.customers || [], append);
		}

		const customerDebouncer = createDebouncer(function () {
			loadCustomers(els.customerSearch ? els.customerSearch.value.trim() : "", 0, false).catch(
				function (error) {
					setStatus(error.message, "error");
				}
			);
		}, 250);

		async function loadContext() {
			state.context = await apiGet("khitmee_ops.api.search.get_counter_context", { mode: mode });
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
				fillSelect(
					els.customer,
					state.context.customers,
					function (row) {
						return row.customer_name || row.name;
					},
					""
				);
				fillSelect(
					els.paymentMode,
					state.context.modes_of_payment,
					function (row) {
						return row.name;
					},
					""
				);
				prependBlank(els.customer, "Choose customer");
				prependBlank(els.paymentMode, "No payment / credit");
				state.customerNextStart = state.context.customers_next_start || 0;
				state.customersHaveMore = !!state.context.customers_have_more;
				if (els.customerMore) els.customerMore.hidden = !state.customersHaveMore;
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
				if (selected) li.scrollIntoView({ block: "nearest" });
			});
		}

		function fitResultsAboveTotals() {
			if (!els.totalsBar) return;
			const anchor = els.search.closest(".scan-panel") || els.search;
			const available = els.totalsBar.getBoundingClientRect().top - anchor.getBoundingClientRect().bottom - 8;
			const maxHeight = Math.max(96, Math.min(384, Math.floor(available)));
			const maxHeightText = maxHeight + "px";
			if (els.results.style.maxBlockSize !== maxHeightText) {
				els.results.style.maxBlockSize = maxHeightText;
			}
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
				button.querySelector(".rate").textContent = config.showRates ? formatMoney(item.rate) : "—";
				li.appendChild(button);
				fragment.appendChild(li);
			});
			els.results.replaceChildren(fragment);
			fitResultsAboveTotals();
			if (els.results.hidden) els.results.hidden = false;
			if (els.search.getAttribute("aria-expanded") !== "true") {
				els.search.setAttribute("aria-expanded", "true");
			}
		}

		async function searchItems(options) {
			const term = els.search.value.trim();
			if (!term || !searchWarehouse()) {
				hideResults();
				return;
			}
			const customer = els.customer && els.customer.value ? els.customer.value : "";
			const priceList = els.priceList && els.priceList.value ? els.priceList.value : state.context.default_price_list;
			const searchKey = [term, searchWarehouse(), priceList, customer, config.showRates ? "rates" : "no-rates"].join("\u001f");
			const selectedItemCode =
				state.searchKey === searchKey && state.searchItems[state.activeIndex]
					? state.searchItems[state.activeIndex].item_code
					: "";
			if (state.searchKey === searchKey && state.searchItems.length && Date.now() - state.searchAt < SEARCH_RESULT_TTL_MS) return;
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
					state.activeIndex = state.searchItems.length ? 0 : -1;
					if (shouldRender) renderResults();
					return;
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
					warehouse: searchWarehouse(),
					price_list: priceList,
					customer: customer || null,
					limit: 10,
					include_rates: config.showRates ? 1 : 0,
				});
				flight = { requestId: requestId, promise: requestPromise, render: shouldRender };
				state.inflightSearches.set(searchKey, flight);
			}
			try {
				const result = await requestPromise;
				if (requestId !== state.searchRequestId || els.search.value.trim() !== term) return;
				const now = Date.now();
				state.searchKey = searchKey;
				state.searchAt = now;
				state.searchItems = result.items || [];
				let selectedIndex = -1;
				if (selectedItemCode) {
					selectedIndex = state.searchItems.findIndex(function (item) {
						return item.item_code === selectedItemCode;
					});
				}
				if (selectedIndex >= 0) {
					state.activeIndex = selectedIndex;
				} else if (selectedItemCode) {
					state.activeIndex = -1;
					setStatus(selectedItemCode + " is no longer available in the current search results.", "error");
				} else {
					state.activeIndex = state.searchItems.length ? 0 : -1;
				}
				if (useCache && state.searchItems.length) {
					state.searchCache.delete(searchKey);
					state.searchCache.set(searchKey, { at: now, items: state.searchItems });
					if (state.searchCache.size > 100) {
						state.searchCache.delete(state.searchCache.keys().next().value);
					}
				}
				if (shouldRender && flight.render) renderResults();
			} catch (error) {
				setStatus(error.message, "error");
			} finally {
				const current = state.inflightSearches.get(searchKey);
				if (current && current.promise === requestPromise) state.inflightSearches.delete(searchKey);
			}
		}

		const searchDebouncer = createDebouncer(searchItems, 100);

		function recomputeTotals() {
			let totalQty = 0;
			let subtotal = 0;
			state.lines.forEach(function (line) {
				totalQty += line.qty;
				subtotal += lineTotal(line);
			});
			state.totalQty = totalQty;
			state.subtotal = subtotal;
		}

		function addItem(item) {
			const existingIndex = state.lineIndexByItemCode.has(item.item_code)
				? state.lineIndexByItemCode.get(item.item_code)
				: -1;
			if (existingIndex >= 0) {
				state.lines[existingIndex].qty += 1;
				recomputeTotals();
				updateLineRow(els.linesBody.children[existingIndex], state.lines[existingIndex], existingIndex);
			} else {
				const line = {
					item_code: item.item_code,
					item_name: item.item_name,
					uom: item.stock_uom,
					qty: 1,
					rate: Number(item.rate || 0),
					actual_qty: Number(item.actual_qty || 0),
				};
				state.lines.push(line);
				state.totalQty += line.qty;
				state.subtotal += lineTotal(line);
				state.lineIndexByItemCode.set(line.item_code, state.lines.length - 1);
				els.linesBody.appendChild(createLineRow(line, state.lines.length - 1));
			}
			els.search.value = "";
			scannerUndoEntries.length = 0;
			scannerRedoEntries.length = 0;
			hideResults();
			renderTotals();
			els.search.focus();
		}

		function removeLine(index) {
			const removed = state.lines[index];
			state.lines.splice(index, 1);
			if (removed) state.lineIndexByItemCode.delete(removed.item_code);
			recomputeTotals();
			const row = els.linesBody.children[index];
			if (row) row.remove();
			for (let position = index; position < state.lines.length; position += 1) {
				state.lineIndexByItemCode.set(state.lines[position].item_code, position);
				updateLineRow(els.linesBody.children[position], state.lines[position], position);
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
			recomputeTotals();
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
			recomputeTotals();
			updateLineRow(els.linesBody.children[index], line, index);
			renderTotals();
		}

		function lineTotal(line) {
			return line.qty * line.rate;
		}

		const lineRowTemplate = document.createElement("tr");
		lineRowTemplate.setAttribute("role", "row");
		lineRowTemplate.innerHTML =
			"<td class='line-item' role='cell'><strong></strong><span></span></td>" +
			"<td class='line-qty' role='cell'><div class='qty-stepper'>" +
			"<button type='button' data-action='dec' aria-label='Decrease quantity'>−</button>" +
			"<input inputmode='decimal' data-action='qty' aria-label='Quantity' />" +
			"<button type='button' data-action='inc' aria-label='Increase quantity'>+</button>" +
			"</div></td>" +
			"<td class='line-uom' role='cell'></td>" +
			"<td class='line-rate numeric' role='cell'></td>" +
			"<td class='line-amount numeric' role='cell'></td>" +
			"<td class='line-actions' role='cell'><button type='button' class='icon-button' data-action='remove' aria-label='Remove line'>×</button></td>";

		function createLineRow(line, index) {
			const tr = lineRowTemplate.cloneNode(true);
			updateLineRow(tr, line, index);
			return tr;
		}

		const lineRowRefs = new WeakMap();
		function refsForLineRow(tr) {
			let refs = lineRowRefs.get(tr);
			if (!refs) {
				refs = {
					itemCode: tr.querySelector("strong"),
					itemName: tr.querySelector(".line-item span"),
					qtyInput: tr.querySelector("input"),
					uom: tr.querySelector(".line-uom"),
					rate: tr.querySelector(".line-rate"),
					amount: tr.querySelector(".line-amount"),
				};
				lineRowRefs.set(tr, refs);
			}
			return refs;
		}

		function updateLineRow(tr, line, index) {
			if (!tr) return;
			tr.dataset.index = index;
			const refs = refsForLineRow(tr);
			const itemCode = refs.itemCode;
			const itemName = refs.itemName;
			const qtyInput = refs.qtyInput;
			const uom = refs.uom;
			const rate = refs.rate;
			const amount = refs.amount;
			const qtyText = String(line.qty);
			const uomText = line.uom || "";
			const rateText = config.showRates ? formatMoney(line.rate) : "—";
			const amountText = config.showRates ? formatMoney(lineTotal(line)) : "—";
			if (itemCode.textContent !== line.item_code) itemCode.textContent = line.item_code;
			if (itemName.textContent !== (line.item_name || "")) itemName.textContent = line.item_name || "";
			if (qtyInput.value !== qtyText) qtyInput.value = qtyText;
			if (uom.textContent !== uomText) uom.textContent = uomText;
			if (rate.textContent !== rateText) rate.textContent = rateText;
			if (amount.textContent !== amountText) amount.textContent = amountText;
		}

		function renderLines() {
			recomputeTotals();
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
			const totalQtyText = formatQty(state.totalQty);
			const subtotalText = config.showRates ? formatMoney(state.subtotal) : totalQtyText;
			const submitDisabled = !state.lines.length || state.submitting;
			if (els.totalQty.textContent !== totalQtyText) els.totalQty.textContent = totalQtyText;
			if (els.subtotal.textContent !== subtotalText) els.subtotal.textContent = subtotalText;
			if (els.submit.disabled !== submitDisabled) els.submit.disabled = submitDisabled;
		}

		function resetLines() {
			state.lines = [];
			state.lineIndexByItemCode.clear();
			state.clientVoucherId = uuid();
			renderLines();
		}

		function validateForm() {
			if (!state.lines.length) {
				throw new Error("Add at least one item before submitting.");
			}
			return config.validate(els);
		}

		async function submit() {
			if (state.submitting) return;
			try {
				const extra = validateForm();
				state.submitting = true;
				els.submit.disabled = true;
				setStatus("Submitting voucher…", "busy");

				const payload = Object.assign(
					{
						client_voucher_id: state.clientVoucherId,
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

				const result = await apiPost(config.submitEndpoint, payload);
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
				resetLines();
				els.search.focus();
			} catch (error) {
				setStatus(error.message, "error");
			} finally {
				state.submitting = false;
				renderTotals();
			}
		}

		els.results.addEventListener("click", function (event) {
			const button = event.target.closest(".search-option-button");
			if (!button || !els.results.contains(button)) return;
			const li = button.closest(".search-option");
			const item = state.searchItems[Number(li.dataset.index)];
			if (item) addItem(item);
		});
		let scannerBuffer = "";
		let scannerFlushTimer = null;
		let scannerInputEventActive = false;
		const scannerUndoEntries = [];
		const scannerRedoEntries = [];
		function dispatchScannerInput(inputType, data) {
			const inputEvent = new InputEvent("input", {
				bubbles: true,
				inputType: inputType,
				data: data,
			});
			scannerInputEventActive = true;
			try {
				els.search.dispatchEvent(inputEvent);
			} finally {
				scannerInputEventActive = false;
			}
		}
		function flushScannerInput() {
			if (scannerFlushTimer !== null) {
				window.clearTimeout(scannerFlushTimer);
				scannerFlushTimer = null;
			}
			if (!scannerBuffer) return;
			const inserted = scannerBuffer;
			scannerBuffer = "";
			const oldValue = els.search.value;
			const start = els.search.selectionStart ?? oldValue.length;
			const end = els.search.selectionEnd ?? oldValue.length;
			scannerUndoEntries.push({
				start: start,
				end: end,
				before: oldValue.slice(start, end),
				inserted: inserted,
			});
			if (scannerUndoEntries.length > 32) scannerUndoEntries.shift();
			scannerRedoEntries.length = 0;
			els.search.value = oldValue.slice(0, start) + inserted + oldValue.slice(end);
			const caret = start + inserted.length;
			if (start !== end || end !== oldValue.length) {
				els.search.setSelectionRange(caret, caret);
			}
			dispatchScannerInput("insertText", inserted);
		}
		function undoScannerInput() {
			const entry = scannerUndoEntries.pop();
			if (!entry) return false;
			const value = els.search.value;
			const insertedEnd = entry.start + entry.inserted.length;
			if (value.slice(entry.start, insertedEnd) !== entry.inserted) {
				scannerUndoEntries.length = 0;
				scannerRedoEntries.length = 0;
				return false;
			}
			els.search.value = value.slice(0, entry.start) + entry.before + value.slice(insertedEnd);
			if (entry.before) {
				els.search.setSelectionRange(entry.start, entry.start + entry.before.length);
			} else {
				els.search.setSelectionRange(entry.start, entry.start);
			}
			scannerRedoEntries.push(entry);
			dispatchScannerInput("deleteContentBackward", null);
			return true;
		}
		function redoScannerInput() {
			const entry = scannerRedoEntries.pop();
			if (!entry) return false;
			const value = els.search.value;
			const beforeEnd = entry.start + entry.before.length;
			if (value.slice(entry.start, beforeEnd) !== entry.before) {
				scannerUndoEntries.length = 0;
				scannerRedoEntries.length = 0;
				return false;
			}
			els.search.value = value.slice(0, entry.start) + entry.inserted + value.slice(beforeEnd);
			const caret = entry.start + entry.inserted.length;
			els.search.setSelectionRange(caret, caret);
			scannerUndoEntries.push(entry);
			dispatchScannerInput("insertText", entry.inserted);
			return true;
		}
		els.search.addEventListener("keydown", function (event) {
			// Scanner output is normally uppercase alphanumeric plus separators.
			if (event.key === "ArrowDown" || event.key === "ArrowUp") {
				flushScannerInput();
				if (!state.searchItems.length) return;
				event.preventDefault();
				const delta = event.key === "ArrowDown" ? 1 : -1;
				state.activeIndex = (state.activeIndex + delta + state.searchItems.length) % state.searchItems.length;
				els.search.setAttribute("aria-activedescendant", "search-option-" + state.activeIndex);
				updateResultSelection();
				return;
			}
			if (event.key === "Enter") {
				event.preventDefault();
				flushScannerInput();
				// Hardware scanners type and hit Enter faster than the debounce; cancel
				// any pending search and resolve the current input, reusing only a bounded fresh scan cache entry.
				searchDebouncer.cancel();
				searchItems({ cache: true, render: false }).then(function () {
					const item = state.activeIndex >= 0 ? state.searchItems[state.activeIndex] : null;
					if (item) addItem(item);
				});
				return;
			}
			if (event.key === "Escape") {
				flushScannerInput();
				hideResults();
				return;
			}
			// Preventing those keydowns keeps Chromium from constructing editor undo commands per scan;
			// lowercase/manual typing keeps the browser's normal editing path. Buffering to
			// a trailing 16 ms quiet window avoids one input-element mutation for every scanner key.
			if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "z") {
				flushScannerInput();
				const handled = event.shiftKey ? redoScannerInput() : undoScannerInput();
				if (handled) event.preventDefault();
				return;
			}
			if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "y") {
				flushScannerInput();
				if (redoScannerInput()) event.preventDefault();
				return;
			}
			const keyCode = event.key.length === 1 ? event.key.charCodeAt(0) : 0;
			const isScannerKey =
				(keyCode >= 48 && keyCode <= 57) || (keyCode >= 65 && keyCode <= 90) || keyCode === 45;
			if (event.ctrlKey || event.metaKey || event.altKey || !isScannerKey) {
				flushScannerInput();
				return;
			}
			event.preventDefault();
			scannerBuffer += event.key;
			if (scannerFlushTimer !== null) window.clearTimeout(scannerFlushTimer);
			scannerFlushTimer = window.setTimeout(flushScannerInput, 16);
		});
		function handleSearchInput() {
			if (!scannerInputEventActive) {
				scannerUndoEntries.length = 0;
				scannerRedoEntries.length = 0;
			}
			// Any typed change invalidates the currently displayed results immediately;
			// a fresh debounced search repopulates them.
			state.searchKey = "";
			state.searchAt = 0;
			state.searchItems = [];
			state.activeIndex = -1;
			hideResults();
			searchDebouncer.schedule();
		}
		els.search.addEventListener("input", handleSearchInput);
		els.search.addEventListener("beforeinput", flushScannerInput);
		if (els.customerSearch) {
			els.customerSearch.addEventListener("input", function () {
				customerDebouncer.schedule();
			});
		}
		if (els.customerMore) {
			els.customerMore.addEventListener("click", function () {
				loadCustomers(state.customerQuery, state.customerNextStart, true).catch(function (error) {
					setStatus(error.message, "error");
				});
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
		formatMoney: formatMoney,
		formatQty: formatQty,
	};
})();
