// Copyright (c) 2015, Frappe Technologies Pvt. Ltd. and Contributors
// License: GNU General Public License v3. See license.txt

frappe.query_reports["Fast Gross Profit"] = {
	filters: [
		{
			fieldname: "company",
			label: __("Company"),
			fieldtype: "Link",
			options: "Company",
			default: frappe.defaults.get_user_default("Company"),
			reqd: 1,
		},
		{
			fieldname: "from_date",
			label: __("From Date"),
			fieldtype: "Date",
			default: erpnext.utils.get_fiscal_year(frappe.datetime.get_today(), true)[1],
			reqd: 1,
		},
		{
			fieldname: "to_date",
			label: __("To Date"),
			fieldtype: "Date",
			default: erpnext.utils.get_fiscal_year(frappe.datetime.get_today(), true)[2],
			reqd: 1,
		},
		{
			fieldname: "sales_invoice",
			label: __("Sales Invoice"),
			fieldtype: "Link",
			options: "Sales Invoice",
		},
		{
			fieldname: "group_by",
			label: __("Group By"),
			fieldtype: "Select",
			options:
				"Invoice\nItem Code\nItem Group\nBrand\nWarehouse\nCustomer\nCustomer Group\nTerritory\nSales Person\nProject\nCost Center\nMonthly\nPayment Term",
			default: "Invoice",
		},
		{
			fieldname: "invoice_page",
			label: __("Invoice Page"),
			fieldtype: "Int",
			default: 1,
			depends_on: "eval:doc.group_by == 'Invoice'",
		},
		{
			fieldname: "item_group",
			label: __("Item Group"),
			fieldtype: "Link",
			options: "Item Group",
		},
		{
			fieldname: "sales_person",
			label: __("Sales Person"),
			fieldtype: "Link",
			options: "Sales Person",
		},
		{
			fieldname: "warehouse",
			label: __("Warehouse"),
			fieldtype: "Link",
			options: "Warehouse",
			get_query: function () {
				var company = frappe.query_report.get_filter_value("company");
				return {
					filters: [["Warehouse", "company", "=", company]],
				};
			},
		},
		{
			fieldname: "cost_center",
			label: __("Cost Center"),
			fieldtype: "MultiSelectList",
			options: "Cost Center",
			get_data: function (txt) {
				return erpnext.utils.get_link_options("Cost Center", txt, {
					company: frappe.query_report.get_filter_value("company"),
				});
			},
		},
		{
			fieldname: "project",
			label: __("Project"),
			fieldtype: "MultiSelectList",
			options: "Project",
			get_data: function (txt) {
				return erpnext.utils.get_link_options("Project", txt, {
					company: frappe.query_report.get_filter_value("company"),
				});
			},
		},
		{
			fieldname: "include_returned_invoices",
			label: __("Include Returned Invoices (Stand-alone)"),
			fieldtype: "Check",
			default: 1,
		},
	],
	onload: function (report) {
		report.page.add_inner_button(__("Export Profit CSV"), function () {
			const filters = report.get_values();
			frappe.call({
				method: "khitmee_ops.api.profit_export.enqueue_export",
				args: { filters },
				callback: function (r) {
					if (!r.message) {
						return;
					}
					const exportLogName = encodeURIComponent(r.message.export_log_name);
					const downloadUrl = `/api/method/khitmee_ops.api.profit_export.download_export?export_log_name=${exportLogName}`;
					frappe.msgprint({
						title: __("Export Profit CSV"),
						indicator: "green",
						message: `${__("Profit CSV export queued.")} <a href="${downloadUrl}">${__("Download when completed")}</a>`,
					});
				},
			});
		});
	},
	tree: true,
	name_field: "parent",
	parent_field: "parent_invoice",
	after_datatable_render: function (datatable) {
		const depth = 3;
		const body = datatable.bodyRenderer;
		const rendered = body?.hyperlist?._config;
		const visible = body?.visibleRowIndices;
		const rows = datatable.datamanager?.getRows?.();
		const cellManager = datatable.cellmanager;
		const scroller = datatable.bodyScrollable;

		// The initial render already opened these rows. A second pass is needed
		// if it would change the tree, the rendered window, or a focused cell.
		if (
			datatable.options?.treeView &&
			rendered &&
			cellManager &&
			!cellManager.$focusedCell &&
			scroller instanceof Element &&
			Array.isArray(rows) &&
			Array.isArray(visible) &&
			rows.length === visible.length &&
			rows.every((row, index) => {
				const meta = row?.meta;
				return (
					meta?.isTreeNodeClose === false &&
					Number.isFinite(meta.indent) &&
					typeof meta.isLeaf === "boolean" &&
					meta.indent <= depth &&
					(meta.isLeaf || meta.indent < depth) &&
					visible[index] === meta.rowIndex
				);
			})
		) {
			const viewport = getComputedStyle(scroller);
			if (rendered.width === viewport.width && rendered.height === viewport.height) return;
		}
		datatable.rowmanager.setTreeDepth(depth);
	},
	formatter: function (value, row, column, data, default_formatter) {
		if (column.fieldname == "sales_invoice" && column.options == "Item" && data && data.indent == 0) {
			column._options = "Sales Invoice";
		} else {
			column._options = "";
		}
		value = default_formatter(value, row, column, data);

		if (data && (data.indent == 0.0 || (row[1] && row[1].content == "Total"))) {
			value = $(`<span>${value}</span>`);
			var $value = $(value).css("font-weight", "bold");
			value = $value.wrap("<p></p>").parent().html();
		}

		return value;
	},
};

erpnext.utils.add_dimensions("Fast Gross Profit", 15);
