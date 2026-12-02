// Collect rendered controls without reading field values or row names.
(function () {
    const visible = (element) => Boolean(element?.getClientRects().length)
        && getComputedStyle(element).visibility !== "hidden";
    const select = (root, selector) => [...root.querySelectorAll(selector)].filter(visible);
    const label = (element) => (
        element.getAttribute("aria-label") || element.getAttribute("data-label")
        || element.getAttribute("title") || element.getAttribute("data-original-title") || element.textContent || ""
    ).trim().replace(/\s+/g, " ").slice(0, 96);
    const controls = ".frappe-control[data-fieldtype], .frappe-control[data-fieldname]";
    const gridOpen = ".btn-open-row, .grid-body .grid-row .row-index";
    const selector = [
        "button", "a[href]", "[role=button]", "[role=menuitem]", "[role=tab]", "summary",
        "input:not([type=hidden])", "select", "textarea", "[contenteditable=true]",
        ".section-head.collapsible", gridOpen, ".grid-row-check",
        ".sort-selector .btn", ".list-row-head .list-row-col", ".filter-button", ".tree-link", ".node-parent",
        ".kn-card-title",
    ].join(",");
    let sequence = 0;
    window.__deskCrawlerInspect = () => {
        const page = select(document, ".page-container, .page-content").at(-1) || document.body;
        const dialogs = select(document, ".modal.show, .modal.in, .modal[aria-modal=true]");
        const elements = select(document, selector).map((element) => {
            const field = element.closest(controls);
            const tag = element.tagName.toLowerCase();
            const editable = ["input", "textarea", "select"].includes(tag) || element.isContentEditable;
            let kind = field && editable ? "field" : tag === "a" ? "link" : "button";
            if (element.matches(".kn-card-title")) kind = "kanban-card";
            else if (element.closest("#navbar-breadcrumbs, .es-breadcrumbs")) kind = "breadcrumb";
            else if (kind !== "field" && element.closest("#desk-dock, .desk-sidebar, .layout-side-section")) kind = "sidebar";
            else if (element.matches(".list-row-container a[data-name], .list-row-container a[data-doctype]")) kind = "list-row";
            else if (element.closest(".grid-row") && !editable) kind = "grid-action";
            else if (element.matches(".tree-link, .node-parent")) kind = "tree-node";
            else if (element.closest(".sort-selector, .list-row-head")) kind = "sort";
            else if (element.closest(".list-paging-area, .btn-more, .list-paging")) kind = "paging";
            else if (element.closest(".filter-button, .filter-selector, .filter-popover, .standard-filter-section")) kind = editable && field ? "field" : "filter";
            else if (element.matches(".section-head.collapsible, [role=tab], [data-toggle=tab], summary")) kind = "section";
            else if (element.closest(".dropdown-menu")) kind = "menu-item";
            else if (element.matches(".dropdown-toggle, [data-toggle=dropdown]")) kind = "menu";
            const rawLabel = element.matches(gridOpen) ? "Expand row" : label(element);
            const fieldLabel = field?.querySelector(".control-label");
            if (!element.dataset.crawlerId) element.dataset.crawlerId = String(++sequence);
            return {
                id: element.dataset.crawlerId,
                kind,
                role: element.getAttribute("role") || (tag === "a" ? "link" : tag),
                label: rawLabel,
                dataLabel: element.getAttribute("data-label") || "",
                fieldLabel: fieldLabel ? label(fieldLabel) : "",
                field: field?.dataset.fieldname || element.dataset.fieldname || "",
                type: field?.dataset.fieldtype || "",
                href: tag === "a" ? element.getAttribute("href") : "",
                disabled: Boolean(element.disabled || element.closest("[aria-disabled=true], .disabled")),
                editable,
                modal: Boolean(element.closest(".modal")),
                expandable: element.matches(gridOpen + ", .tree-link, .node-parent, [aria-expanded]"),
            };
        });
        const active = window.cur_frm;
        const quickEntry = window.frappe?.quick_entry;
        const route = window.frappe?.get_route?.() || [];
        const keyboard = window.frappe?.ui?.keys;
        const shortcuts = new Set(Object.keys(keyboard?.handlers || keyboard?.shortcuts || {}));
        for (const group of keyboard?.get_shortcut_groups?.() || []) {
            for (const entry of group.shortcuts) shortcuts.add(entry.shortcut);
        }
        const shortcutDetails = [];
        for (const entry of keyboard?.standard_shortcuts || []) {
            if (!entry?.shortcut) continue;
            let enabled = true;
            try {
                enabled = entry.condition ? Boolean(entry.condition()) : true;
            } catch (_error) {
                enabled = false;
            }
            if (enabled) {
                shortcuts.add(entry.shortcut);
                shortcutDetails.push({
                    keys: entry.shortcut,
                    description: entry.description || "",
                    scope: entry.page ? "page" : "global",
                });
            }
        }
        const counts = Object.fromEntries(Object.entries({
            rows: ".list-row-container, .dt-row, .grid-row",
            controls,
            buttons: "button",
            menu_items: ".dropdown-menu a, [role=menuitem]",
            tree_nodes: ".tree-node",
            kanban_columns: ".kanban-column, .kn-column",
            kanban_cards: ".kanban-card, .kn-card",
            dialogs: ".modal.show, .modal.in, .modal[aria-modal=true]",
        }).map(([key, pattern]) => [key, select(document, pattern).length]));
        return {
            elements,
            route,
            path: location.pathname,
            pageName: page.closest("[data-page-route]")?.dataset.pageRoute || "",
            formType: active?.doctype || "",
            formName: active?.docname || "",
            formNew: Boolean(active?.doc?.__islocal),
            quickEntryType: quickEntry?.doc?.__islocal && visible(quickEntry.$wrapper?.[0]) ? quickEntry.doctype : "",
            reportName: window.frappe?.query_report?.report_doc?.name || "",
            view: window.cur_list?.view || window.cur_list?.view_name || "",
            markers: Object.fromEntries(Object.entries({
                list: ".list-view, .list-row-container, .frappe-list, .result, .no-result",
                form: ".form-layout",
                report: ".report-wrapper, .frappe-report, .datatable, .report-view",
                "query-report": ".query-report, .report-wrapper, .report-summary, .datatable",
                print: ".print-preview, .print-format, .print-wrapper, .print-preview-wrapper, .preview-beta-wrapper, .print-preview-sidebar",
                kanban: ".kanban-board, .kanban-column, .kanban-v2-container, .kn-board, .kn-column",
                calendar: ".fc, .calendar",
                dashboard: ".dashboard-view, .dashboard-charts",
                tree: ".tree, .tree-node",
                workspace: ".workspace, .workspace-page, .widget-group, .codex-editor",
                page: ".page-head, .page-content, .desktop-container",
            }).map(([key, pattern]) => [key, Boolean(select(document, pattern).length)])),
            counts,
            dialogFields: dialogs.map((dialog) => ({
                title: dialog.querySelector(".modal-title")?.textContent?.trim() || "",
                body: (dialog.querySelector(".modal-body")?.textContent || "").trim().replace(/\s+/g, " ").slice(0, 500),
                buttons: select(dialog, ".modal-footer button, .modal-header button").map(label).filter(Boolean).slice(0, 8),
                fields: select(dialog, controls).map((field) => [field.dataset.fieldname, field.dataset.fieldtype]),
            })),
            alerts: select(document, ".es-toast__message, .desk-alert, .alert-message, .toast, [role=alert]").map(label),
            indicators: select(document, ".page-head .indicator-pill, .page-head .indicator").map(label),
            shortcuts: [...shortcuts].map((keys) => ({keys})),
            shortcutDetails,
        };
    };
})();
