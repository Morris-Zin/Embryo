"""Drive stock ERPNext Desk in Microsoft Edge through Playwright."""

import json
import re
import time
from urllib.parse import parse_qsl, urlsplit

from drivers import PAGE_SLUGS, ActionError, SetupError, canonical_route, numeric_value, route_parts


def desk_route(url):
    return canonical_route(url)

ACRONYMS = {"pos": "POS", "uom": "UOM", "gst": "GST", "hsn": "HSN", "bom": "BOM", "gl": "GL"}
WORKSPACE_SLUGS = {
    "accounting", "assets", "buying", "crm", "hr", "manufacturing", "payroll",
    "projects", "quality-management", "selling", "setup", "stock", "support", "users",
}
VIEW_NAMES = {
    "report": "Report", "dashboard": "Dashboard", "tree": "Tree",
    "kanban": "Kanban", "calendar": "Calendar", "list": "List",
}
DESK_MARKERS = {
    "list": ".list-view, .list-row-container, .frappe-list, .result, .no-result",
    "form": ".form-layout",
    "report": ".report-wrapper, .frappe-report, .datatable, .report-view",
    "query-report": ".query-report, .report-wrapper, .report-summary, .datatable",
    "print": ".print-preview, .print-format, .print-wrapper, .print-preview-wrapper, .preview-beta-wrapper, .print-preview-sidebar",
    "kanban": ".kanban-v2-container, .kanban-board, .kanban-column, .kn-board, .kn-column",
    "calendar": ".fc, .calendar",
    "dashboard": ".dashboard-view, .dashboard-charts",
    "tree": ".tree, .tree-node",
    "workspace": ".workspace, .workspace-page, .widget-group, .codex-editor",
    "page": ".page-head, .page-content, .desktop-container",
}


def humanize_slug(value):
    return " ".join(ACRONYMS.get(part, part.capitalize()) for part in value.split("-"))


def visible_marker(selector):
    return ", ".join(part.strip() + ":visible" for part in selector.split(","))


def desk_route_archetype(route):
    parts = route_parts(canonical_route(route))
    if not parts:
        return "workspace"
    if parts[0] == "query-report":
        return "query-report"
    if parts[0] == "print":
        return "print"
    if len(parts) == 1:
        return "workspace" if parts[0] in WORKSPACE_SLUGS else (
            "page" if parts[0] in PAGE_SLUGS else "list"
        )
    if len(parts) >= 3 and parts[1] == "view":
        return parts[2]
    return "form"


def desk_route_parts(route):
    """Translate the shared `/app` route vocabulary to Frappe's internal route tuple."""
    parts = route_parts(canonical_route(route))
    if not parts:
        return []
    if len(parts) == 1:
        if parts[0] in WORKSPACE_SLUGS or parts[0] in PAGE_SLUGS:
            return [parts[0]]
        return ["List", humanize_slug(parts[0]), "List"]
    if parts[0] == "query-report" and len(parts) >= 2:
        return ["query-report", parts[1]]
    if parts[0] == "print" and len(parts) >= 3:
        return ["print", humanize_slug(parts[1]), parts[2]]
    if len(parts) == 4 and parts[1:3] == ["view", "kanban"]:
        return ["List", humanize_slug(parts[0]), "Kanban", parts[3]]
    if len(parts) >= 3 and parts[1] == "view":
        return ["List", humanize_slug(parts[0]), VIEW_NAMES.get(parts[2], parts[2].capitalize())]
    if len(parts) == 2:
        return ["Form", humanize_slug(parts[0]), parts[1]]
    raise ActionError(f"No Desk route mapping for {route}")


def argument_shape(value):
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, int):
        return "integer"
    if isinstance(value, float):
        return "float"
    if isinstance(value, list):
        return "array"
    if isinstance(value, dict):
        return "object"
    return "string"


def values_shape(values):
    return {key: argument_shape(value) for key, value in values.items()}


def storage_state_from_cookies(url, cookies):
    host = urlsplit(url).hostname
    secure = urlsplit(url).scheme == "https"
    state_cookies = []
    for cookie in cookies:
        same_site = cookie.get_nonstandard_attr("SameSite") or cookie.get_nonstandard_attr("samesite") or "Lax"
        if same_site not in {"Strict", "Lax", "None"}:
            same_site = "Lax"
        state_cookies.append({
            "name": cookie.name,
            "value": cookie.value,
            "domain": (cookie.domain or host).lstrip("."),
            "path": cookie.path or "/",
            "expires": float(cookie.expires) if cookie.expires else -1,
            "httpOnly": cookie.name == "sid" or bool(cookie.get_nonstandard_attr("HttpOnly")),
            "secure": bool(cookie.secure or secure),
            "sameSite": same_site,
        })
    return {"cookies": state_cookies, "origins": []}


def storage_state_from_bench(credentials, bench):
    state = storage_state_from_cookies(credentials.url, bench.cookie_jar)
    if not any(cookie["name"] == "sid" and cookie["value"] for cookie in state["cookies"]):
        raise ValueError("Bench login did not produce a reusable session cookie")
    return state


class WebSession:
    def __init__(self, storage_state, headed=False):
        from playwright.sync_api import sync_playwright

        self.storage_state = storage_state
        self.playwright = sync_playwright().start()
        try:
            self.browser = self.playwright.chromium.launch(channel="msedge", headless=not headed)
        except BaseException:
            self.playwright.stop()
            raise

    def driver(self, credentials, context, viewport):
        return WebDriver(
            credentials, context, viewport,
            browser=self.browser, storage_state=self.storage_state,
        )

    def close(self):
        try:
            self.browser.close()
        finally:
            self.playwright.stop()


class WebDriver:
    def __init__(self, credentials, context, viewport, headed=False, *, browser=None, storage_state=None):
        from playwright.sync_api import Error, TimeoutError, sync_playwright

        self.playwright_error = Error
        self.timeout_error = TimeoutError
        self.credentials = credentials
        self.fixture = context
        self.playwright = None
        self.owns_browser = browser is None
        if self.owns_browser:
            self.playwright = sync_playwright().start()
            try:
                browser = self.playwright.chromium.launch(channel="msedge", headless=not headed)
            except BaseException:
                self.playwright.stop()
                raise
        self.browser = browser
        try:
            options = {
                "base_url": credentials.url,
                "viewport": {"width": viewport[0], "height": viewport[1]},
                "device_scale_factor": 1, "color_scheme": "light", "reduced_motion": "reduce",
            }
            if storage_state is not None:
                options["storage_state"] = storage_state
            self.session = self.browser.new_context(**options)
            if storage_state is None:
                self.login()
            self.page = self.session.new_page()
            self.page.set_default_timeout(15000)
            self.rpc_log = []
            self.route_bodies = {}
            self.page.on("request", self.record_request)
            self.page.route(credentials.url + "/api/method/**", self.retry_busy_request)
        except BaseException:
            self.close()
            raise

    def login(self):
        response = None
        for attempt in range(8):
            try:
                response = self.session.request.post("/api/method/login", form={
                    "usr": self.credentials.user, "pwd": self.credentials.password,
                }, timeout=15000)
            except Exception as error:
                raise ActionError(f"Desk login request failed ({type(error).__name__})") from None
            if response.status != 429:
                break
            retry_after = response.headers.get("retry-after")
            try:
                delay = min(float(retry_after), 20) if retry_after else min(2.0 ** attempt, 15.0)
            except ValueError:
                delay = min(2.0 ** attempt, 15.0)
            time.sleep(delay)
        if response is None or not response.ok:
            status = response.status if response is not None else "unavailable"
            raise ActionError(f"Desk login returned HTTP {status}")

    def close(self):
        try:
            try:
                if hasattr(self, "page") and not self.page.is_closed():
                    self.page.unroute_all(behavior="wait")
            finally:
                if hasattr(self, "session"):
                    self.session.close()
                if self.owns_browser and hasattr(self, "browser"):
                    self.browser.close()
        finally:
            if self.playwright is not None:
                self.playwright.stop()

    def retry_busy_request(self, route):
        # Retry the bench proxy's admission rejection. Keep the original
        # method, headers and body, and forward the real response to Desk.
        method = urlsplit(route.request.url).path.rsplit("/", 1)[-1]
        timeout = 45000 if method in {"frappe.desk.form.save.savedocs", "frappe.desk.form.save.cancel"} else 15000
        for attempt in range(6):
            try:
                response = route.fetch(timeout=timeout, max_redirects=0)
            except self.playwright_error:
                # Playwright includes authenticated request headers in fetch errors.
                if not self.page.is_closed():
                    route.abort()
                return
            if response.status != 429 or attempt == 5:
                try:
                    self.route_bodies[route.request] = response.body()
                except Exception:
                    pass
                try:
                    route.fulfill(response=response)
                except self.playwright_error as error:
                    if "already handled" not in str(error) and not self.page.is_closed():
                        try:
                            route.abort()
                        except self.playwright_error:
                            pass
                return
            response.dispose()
            time.sleep(0.16 * (attempt + 1))

    def record_request(self, request):
        parsed = urlsplit(request.url)
        if not parsed.path.startswith("/api/"):
            return

        def typed(value):
            try:
                return json.loads(value)
            except (TypeError, ValueError):
                return value

        query = values_shape({key: typed(value) for key, value in parse_qsl(parsed.query, keep_blank_values=True)})
        form = {}
        body = request.post_data
        if body:
            content_type = request.headers.get("content-type", "")
            try:
                if "json" in content_type:
                    data = json.loads(body)
                    form = values_shape(data if isinstance(data, dict) else {"body": data})
                else:
                    form = values_shape({key: typed(value) for key, value in parse_qsl(body, keep_blank_values=True)})
            except (TypeError, ValueError):
                form = {"body": "string"}
        self.rpc_log.append({"method": request.method, "path": parsed.path, "query": query, "form": form})
        del self.rpc_log[:-500]

    def rpc_calls(self):
        return list(self.rpc_log)

    def dom_snapshot(self):
        return self.page.evaluate(
            """() => {
                const visible = (element) => Boolean(element.offsetWidth || element.offsetHeight || element.getClientRects().length);
                const count = (selector) => [...document.querySelectorAll(selector)].filter(visible).length;
                return {
                    buttons: count('button, [role="button"]'),
                    dialogs: count('.modal.show, .modal.in, [role="dialog"]'),
                    menu_items: count('.dropdown-menu li, .dropdown-item'),
                    tree_nodes: count('.tree-node'),
                    rows: count('.list-row-container'),
                    grid_rows: count('.grid-row'),
                };
            }"""
        )

    def dialog_fields(self):
        return self.page.evaluate(
            """() => [...document.querySelectorAll('.modal.show, .modal.in, [role="dialog"]')]
                .filter((dialog) => Boolean(dialog.offsetWidth || dialog.offsetHeight || dialog.getClientRects().length))
                .map((dialog) => ({
                    title: dialog.querySelector('.modal-title, [role="heading"]')?.textContent?.trim() || '',
                    fields: [...dialog.querySelectorAll('.frappe-control[data-fieldname]')].map((control) => [
                        control.dataset.fieldname, control.dataset.fieldtype || '',
                    ]),
                }))"""
        )

    def boot_desk(self):
        router_ready = "Boolean(window.frappe?.set_route && window.frappe?.get_route?.())"
        try:
            ready = self.page.evaluate(router_ready)
        except self.playwright_error:
            ready = False
        if ready:
            return
        for attempt in range(2):
            self.navigate("/app", wait_until="domcontentloaded")
            try:
                self.page.wait_for_function(router_ready, timeout=25000)
                return
            except self.timeout_error as error:
                if attempt == 1:
                    raise SetupError("Desk boot did not expose the router after two attempts") from error

    def navigate(self, route, wait_until="commit"):
        for attempt in range(5):
            try:
                response = self.page.goto(route, wait_until=wait_until, timeout=20000)
            except self.playwright_error as error:
                transient = isinstance(error, self.timeout_error) or any(
                    code in str(error) for code in ("net::ERR_ABORTED", "net::ERR_INSUFFICIENT_RESOURCES")
                )
                if not transient:
                    raise
                if attempt == 4:
                    raise SetupError("Desk navigation could not load the page after five attempts") from error
                time.sleep(0.35)
                continue
            if response is None or response.ok:
                return
            if response.status >= 500:
                raise SetupError(f"Desk navigation returned HTTP {response.status}")
            if response.status != 429:
                raise ActionError(f"Desk navigation returned HTTP {response.status}")
            if attempt == 4:
                raise SetupError("Desk navigation remained rate-limited after five attempts")
            time.sleep(min(3 * (2 ** attempt), 15))

    def wait_for_shared_route(self, expected, timeout=20):
        try:
            self.page.wait_for_url(lambda url: canonical_route(url) == expected,
                                   wait_until="commit", timeout=timeout * 1000)
        except self.timeout_error as error:
            raise ActionError(f"Desk navigation ended at {canonical_route(self.page.url)}") from error

    def open_route(self, route):
        # The oracle crawler navigates through Desk's client-side router after
        # booting `/app`. Directly requesting deep `/desk/<module>/...` URLs is
        # not equivalent: several tree/list/page routes are slow or invalid as
        # server entry points even though they are valid SPA destinations.
        expected = canonical_route(route)
        internal = desk_route_parts(expected)
        module = {"Item": "stock", "Customer": "selling", "Sales Order": "selling"}.get(
            internal[1] if len(internal) == 3 else None,
        )
        if module and internal[0] == "List" and internal[2] == "List":
            self.navigate(f"/desk/{module}" + expected.removeprefix("/app"))
            self.page.locator(visible_marker(DESK_MARKERS["list"])).first.wait_for(timeout=20000)
            return
        if len(internal) == 3 and internal[0] == "Form" and internal[2] != "new":
            # Owner form scenarios exercise the document's interactive controls.
            # A fresh deep link mounts the full form view; the SPA router can expose
            # the title/breadcrumb before those controls are interactable.
            deep_route = f"/desk/{module}" + expected.removeprefix("/app") if module else expected
            self.navigate(deep_route)
            self.page.locator(".page-head:visible").first.wait_for(timeout=20000)
            return
        self.boot_desk()
        if internal:
            self.page.evaluate("(parts) => { window.frappe.set_route(...parts); }", internal)
        else:
            self.page.evaluate("() => { window.frappe.set_route(); }")
        self.wait_for_shared_route(expected)
        marker = DESK_MARKERS.get(desk_route_archetype(expected), DESK_MARKERS["page"])
        self.page.locator(visible_marker(marker)).first.wait_for(timeout=20000)

    def click_sidebar(self, label):
        sidebar = self.page.locator("#desk-dock:visible")
        sidebar.get_by_role("button", name=label, exact=True).click()

    def toggle_sidebar_section(self, label):
        self.page.locator(".body-sidebar .section-item > .standard-sidebar-item").filter(
            has=self.page.get_by_text(label, exact=True),
        ).locator(".drop-icon").click()

    def sidebar_snapshot(self):
        return self.page.evaluate("""() => {
            const panel = document.querySelector('.body-sidebar');
            const icon = element => element?.querySelector('use')?.getAttribute('href')?.replace('#icon-', '') || '';
            if (!panel?.getBoundingClientRect().width) return null;
            const rows = [...panel.querySelectorAll('.sidebar-items .sidebar-item-container')]
                .filter(row => row.getBoundingClientRect().height)
                .map(row => {
                    const item = row.querySelector(':scope > .standard-sidebar-item');
                    const section = row.classList.contains('section-item');
                    const toggle = section && item.querySelector('.drop-icon[data-state]');
                    return {
                        label: item.querySelector('.sidebar-item-label').textContent.trim(),
                        icon: icon(item.querySelector('.sidebar-item-icon')),
                        active: item.classList.contains('active-sidebar'),
                        indent: Number(row.parentElement.classList.contains('nested-container')),
                        section,
                        collapsible: Boolean(toggle),
                        expanded: Boolean(section && row.querySelector(':scope > .nested-container')
                            ?.getBoundingClientRect().height),
                    };
                });
            return {title: panel.querySelector('.header-title').textContent.trim(),
                icon: icon(panel.querySelector('.header-logo')), rows};
        }""")

    def sidebar_region(self, path):
        bounds = self.page.locator(".body-sidebar:visible").bounding_box()
        self.screenshot(path)
        return 0, bounds["y"], bounds["x"] + bounds["width"], bounds["y"] + bounds["height"]

    def click_breadcrumb(self, index):
        self.click_with_dialog_retry(self.page.locator(".page-head:visible a, #navbar-breadcrumbs a:visible").nth(index))

    def open_list_row(self, index=0, name=None):
        rows = self.page.locator(".list-row-container:visible a[data-doctype]")
        target = rows.nth(index) if name is None else self.page.locator(
            f'.list-row-container:visible a[data-name="{name}"]'
        ).first
        fixtures = {self.fixture.get("document"), *self.fixture.get("fixtures", {}).values()}
        if target.get_attribute("data-name") not in fixtures:
            raise ActionError("List interaction requires a disposable fixture document")
        target.click()

    def set_field(self, field, value):
        if self.route() != f"/app/item/{self.fixture['document']}":
            raise ActionError("Field edits require the disposable Item")
        control = self.form_field(field)
        editor = control.locator('[contenteditable="true"], textarea, input:not([type="hidden"])').first
        editor.click()
        editor.press("Control+a")
        self.page.keyboard.insert_text(value)
        editor.press("Tab")

    def form_field(self, field):
        control = self.page.locator(f'.form-layout .frappe-control[data-fieldname="{field}"]').first
        control.wait_for(state="attached")
        if not control.is_visible():
            pane = control.locator("xpath=ancestor::div[contains(concat(' ', normalize-space(@class), ' '), ' tab-pane ')][1]")
            if pane.count() and not pane.is_visible():
                tab = pane.get_attribute("id")
                self.page.locator(f'[href="#{tab}"]:visible, [data-bs-target="#{tab}"]:visible, [aria-controls="{tab}"]:visible').first.click(timeout=4000)
        if not control.is_visible():
            section = control.locator("xpath=ancestor::div[contains(concat(' ', normalize-space(@class), ' '), ' form-section ')][1]")
            section.locator(".section-head.collapsed:visible").click()
        return control

    def select_field(self, field, label, value):
        if self.route() != f"/app/item/{self.fixture['document']}":
            raise ActionError("Select edits require the disposable Item")
        select = self.form_field(field).locator("select:visible")
        select.focus()
        options = select.locator("option").all_text_contents()
        current = select.evaluate("el => el.selectedIndex")
        index = options.index(value)
        for _ in range(abs(current - index)):
            select.press("ArrowDown" if current < index else "ArrowUp")
        select.press("Tab")
        if select.input_value() != value:
            raise ActionError(f"{label} did not select {value}")

    def choose_link(self, field, label, target, query, choice):
        draft_customer = self.is_new_delivery_note() and field == "customer" and choice == self.fixture.get("customer")
        if self.route() != f"/app/item/{self.fixture['document']}" and not draft_customer:
            raise ActionError("Link edits require a disposable fixture")
        if draft_customer:
            self.page.wait_for_function(
                "() => Boolean(window.cur_frm?.doc?.company && cur_frm.doc.conversion_rate && cur_frm.doc.plc_conversion_rate)",
                timeout=20000,
            )
            self.close_delivery_note_dashboard_error()
        control = self.form_field(field)
        editor = control.locator("input:visible").first
        editor.fill(query)
        if choice is not None:
            result = self.page.get_by_text(choice, exact=True).filter(visible=True).last
            if draft_customer:
                self.close_delivery_note_dashboard_error()
            result.click()
            if draft_customer:
                self.page.wait_for_function(
                    """choice => cur_frm.doc.customer === choice && cur_frm.doc.customer_name === choice
                        && !cur_frm.updating_party_details && !frappe.request.ajax_count""",
                    arg=choice, timeout=20000,
                )

    def control_shown(self, label):
        text = self.page.get_by_text(label, exact=True).or_(
            self.page.get_by_role("textbox", name=label, exact=True),
        )
        return any(node.is_visible() for node in text.all())

    def grid_action(self, table, label, operation, row=1, field=None, value=None):
        if operation == "link" and self.is_new_delivery_note() and self.fixture.get("customer") \
                and table == "items" and field == "item_code" and value == self.fixture["document"]:
            grid = self.form_field(table)
            entry = grid.locator(f'.grid-row[data-idx="{row}"]:visible').first
            if not entry.count():
                grid.locator(".grid-add-row:visible").first.click()
            entry.locator('.grid-static-col[data-fieldname="item_code"]').first.click()
            entry.locator('input[data-fieldname="item_code"]:visible').first.fill(value)
            self.page.get_by_text(value, exact=True).filter(visible=True).last.click()
            self.page.wait_for_function(
                """([row, value]) => {
                    const item = cur_frm.doc.items?.[row - 1];
                    return item?.item_code === value && item.uom && item.qty > 0 && !frappe.request.ajax_count;
                }""",
                arg=[row, value], timeout=20000,
            )
            self.close_delivery_note_dashboard_error()
            return
        if self.route() not in {f"/app/item/{self.fixture['document']}",
                                f"/app/sales-order/{self.fixture.get('order')}"}:
            raise ActionError("Grid edits require a disposable fixture")
        self.page.wait_for_function(
            "table => Boolean(window.cur_frm?.fields_dict[table]?.grid?.grid_rows)", arg=table,
        )
        grid = self.form_field(table)
        if operation == "add":
            grid.locator(".grid-add-row:visible").first.click()
            return
        if operation == "link" and (table, field, value) == ("taxes", "account_head", self.fixture.get("tax_account")):
            if self.route() != f"/app/sales-order/{self.fixture.get('order')}":
                raise ActionError("Account selection requires the disposable Sales Order")
            entry = grid.locator(f'.grid-row[data-idx="{row}"]:visible').first
            entry.locator('.grid-static-col[data-fieldname="account_head"]').first.click()
            entry.locator('input[data-fieldname="account_head"]:visible').first.fill(value)
            self.page.get_by_text(value, exact=True).filter(visible=True).last.click()
            return
        editor_title = self.page.get_by_text(f"Editing Row #{row}", exact=True).filter(visible=True).first
        entry = grid.locator(f'.grid-row[data-idx="{row}"]:visible').first
        if operation == "inline":
            if editor_title.is_visible():
                self.page.keyboard.press("Escape")
                editor_title.wait_for(state="hidden")
            cell = entry.locator(f'.grid-static-col[data-fieldname="{field}"]').first
            cell.click()
            editor = entry.locator(f'input[data-fieldname="{field}"]:visible').first
            editor.fill(value)
            editor.press("Tab")
            if editor_title.is_visible():
                self.page.keyboard.press("Escape")
                editor_title.wait_for(state="hidden")
        elif operation == "move_up":
            previous = grid.locator(f'.grid-row[data-idx="{row - 1}"]:visible').first
            entry.locator(".row-index").first.drag_to(previous.locator(".row-index").first)
        else:
            if not editor_title.is_visible():
                entry.locator(".btn-open-row:visible").first.click()
            editor_title.wait_for()
            if operation == "delete":
                self.page.get_by_role("button", name="Delete", exact=True).filter(visible=True).first.click()
            elif operation == "edit":
                editor = grid.locator(f'.grid-row-open input[data-fieldname="{field}"]:visible').first
                editor.fill(value)
                editor.press("Tab")
                self.page.wait_for_function(
                    "([table, row, field, value]) => String(cur_frm.doc[table][row - 1][field]) === value",
                    arg=[table, row, field, value],
                )
                self.page.keyboard.press("Escape")
                editor_title.wait_for(state="hidden")
            elif operation == "open":
                self.page.keyboard.press("Escape")
                editor_title.wait_for(state="hidden")
            else:
                raise ActionError(f"Unknown grid operation {operation}")

    def form_number(self, field, label, table=None, row=1):
        if table:
            grid = self.form_field(table)
            cell = grid.locator(
                f'.grid-row[data-idx="{row}"]:visible .grid-static-col[data-fieldname="{field}"]',
            ).first
            return numeric_value(cell.evaluate("""cell => {
                const input = [...cell.querySelectorAll('input')].find(node => node.getClientRects().length);
                return input ? input.value : cell.innerText;
            }"""))
        return numeric_value(self.form_field(field).locator(".control-value:visible").first.inner_text())

    def click_with_dialog_retry(self, locator):
        try:
            locator.click(timeout=7000)
        except Exception:
            close = self.page.locator(".modal:visible .btn-close, .modal:visible .btn-modal-close").first
            if not close.count():
                raise
            close.click()
            locator.click()

    def click_control(self, label, scope=None):
        if scope == "connection":
            self.page.locator(f'.document-link-badge[data-doctype="{label}"]:visible .badge-link').click()
        elif scope == "create_connection":
            self.page.locator(f'.document-link[data-doctype="{label}"]:visible .btn-new:visible').click()
        elif label == "Document actions":
            self.page.locator(".page-head:visible .menu-btn-group button").first.click()
        elif label == "Close Error":
            close = self.page.locator(".modal:visible .btn-close, .modal:visible .btn-modal-close").first
            if close.count():
                close.click()
        elif label == "Clear all filters":
            clear = self.page.get_by_role("button", name=re.compile(r"^(Clear all filters|Clear filters)$", re.I)).filter(visible=True).first
            if clear.count():
                self.click_with_dialog_retry(clear)
        elif label == "Filter":
            self.click_with_dialog_retry(self.page.get_by_role("button", name=re.compile(r"^Filter(?: \d+)?$", exact=True) if False else re.compile(r"^Filter(?: \d+)?$", re.I)).filter(visible=True).first)
        elif label == "Close Quick Entry":
            self.page.locator(".modal:visible .modal-header .btn-modal-close").first.click()
        elif label == "Close Email":
            self.page.locator(".modal:visible .modal-header .btn-modal-close").first.click()
        else:
            button = self.page.get_by_role("button", name=label, exact=True).filter(visible=True)
            if button.count():
                self.click_with_dialog_retry(button.first)
            else:
                text = self.page.get_by_text(label, exact=True).filter(visible=True).first
                event = text.locator("xpath=ancestor::*[contains(concat(' ', normalize-space(@class), ' '), ' fc-event ')][1]")
                number = text.locator("xpath=ancestor::*[contains(concat(' ', normalize-space(@class), ' '), ' number-widget-box ')][1]")
                if event.count():
                    event.evaluate("node => node.click()")
                elif number.count():
                    number.locator(".widget-body").first.click()
                else:
                    self.click_with_dialog_retry(text)

    def field_editor(self, field):
        controls = self.page.locator(f'.frappe-control[data-fieldname="{field}"]')
        controls.first.wait_for(state="attached")
        visible = controls.filter(visible=True).first
        try:
            visible.wait_for(timeout=2000)
            control = visible
        except Exception:
            control = controls.first
        return control.locator('[contenteditable="true"], textarea, input:not([type="hidden"]), select').first

    def focus_field(self, field):
        close = self.page.locator(".modal:visible .btn-close, .modal:visible .btn-modal-close").first
        if close.count():
            close.click()
        form_control = self.page.locator(f'.form-layout .frappe-control[data-fieldname="{field}"]').first
        if form_control.count():
            editor = self.form_field(field).locator('[contenteditable="true"], textarea, input:not([type="hidden"]), select').first
        else:
            editor = self.field_editor(field)
            if not editor.is_visible():
                filter_button = self.page.get_by_role("button", name=re.compile(r"^Filter(?: \d+)?$", re.I)).filter(visible=True).first
                if filter_button.count():
                    self.click_with_dialog_retry(filter_button)
                    editor = self.field_editor(field)
        self.click_with_dialog_retry(editor)

    def set_filter(self, field, value):
        editor = self.field_editor(field)
        editor.click()
        editor.press("Control+a")
        self.page.keyboard.insert_text(str(value))
        editor.press("Enter")

    def add_filter(self, field, value):
        add = self.page.get_by_role("button", name=re.compile(r"^(Add )?Filter( \d+)?$", re.I)).filter(visible=True).first
        if add.count():
            self.click_with_dialog_retry(add)
        self.set_filter(field, value)

    def toggle_sort(self, field):
        column = self.page.locator(f'.list-head [data-fieldname="{field}"], .list-head .list-row-col:has-text("{field}")').first
        if column.count():
            column.click()
            return
        self.page.locator(".list-head").get_by_text(field, exact=True).first.click()

    def load_more(self):
        self.click_with_dialog_retry(self.page.get_by_role("button", name=re.compile(r"Load More", re.I)).first)

    def set_page_size(self, size):
        paging = self.page.locator(".list-paging-area:visible, .report-paging-area:visible, .list-paging:visible").first
        direct = paging.get_by_text(str(size), exact=True).filter(visible=True).first
        if direct.count():
            self.click_with_dialog_retry(direct)
            return
        self.click_with_dialog_retry(paging.locator("button").first)
        menu = self.page.locator(".dropdown-menu:visible").get_by_text(str(size), exact=True).first
        if menu.count():
            menu.click()
        else:
            self.click_with_dialog_retry(paging.get_by_text(str(size), exact=True).filter(visible=True).first)

    def expand_grid_row(self, field, index):
        grid = self.page.locator(f'.frappe-control[data-fieldname="{field}"]').first
        row = grid.locator(".grid-row").nth(index)
        row.click()

    def toggle_tree_node(self, index):
        node = self.page.locator(".tree-node:visible").nth(index)
        self.click_with_dialog_retry(node.locator(".tree-label, .tree-link").first)

    def move_kanban_card(self, card, column):
        disposable = set(self.fixture.get("fixtures", {}).values())
        if card not in disposable:
            raise ActionError("Kanban moves require a disposable fixture card")
        source = self.page.locator(".kn-card:visible, .kanban-card:visible").filter(has_text=card).first
        source.wait_for(timeout=10000)
        target = self.page.locator(".kn-column:visible, .kanban-column:visible").filter(
            has=self.page.locator(f'text="{column}"')
        ).first
        if not target.count():
            target = self.page.locator(".kn-column:visible, .kanban-column:visible").filter(has_text=column).first
        try:
            source.drag_to(target)
        except Exception:
            close = self.page.locator(".modal:visible .btn-close, .modal:visible .btn-modal-close").first
            if not close.count():
                raise
            close.click()
            source.drag_to(target)
        self.page.wait_for_timeout(500)

    def press(self, keys):
        self.page.keyboard.press(keys)

    def service_pending_requests(self):
        # Calls into synchronous Playwright dispatch intercepted browser requests.
        self.page.evaluate("() => undefined")

    def click_action(self, action_name):
        if action_name == "Save":
            self.page.locator(".page-head:visible").get_by_role("button", name="Save", exact=True).click()
        elif action_name in {"Submit", "Cancel", "Amend"}:
            order = self.fixture.get("order", "")
            if not order.startswith("e2e-") or self.route() != f"/app/sales-order/{order}":
                raise ActionError("Lifecycle actions require the disposable Sales Order")
            self.page.locator(".page-head:visible").get_by_role("button", name=action_name, exact=True).click(timeout=45000)
        elif action_name == "Remove tag":
            row = self.page.locator(".form-tags:visible .form-tag-row").filter(
                has=self.page.get_by_text(self.fixture.get("tag", "e2e-test"), exact=True)
            )
            row.get_by_role("button", name="Remove", exact=True).click()
        elif action_name == "Delete comment":
            timeline = self.page.locator(".timeline-item").filter(has_text=self.fixture["comment"])
            try:
                timeline.wait_for(timeout=3500)
            except self.timeout_error:
                self.open_route(f"/app/item/{self.fixture['document']}")
            timeline.hover()
            timeline.locator(".more-actions .dropdown-toggle, .more-actions [data-toggle='dropdown']").first.click()
            timeline.get_by_text("Delete", exact=True).click()
            self.page.locator(".modal:visible").get_by_role("button", name="Yes", exact=True).click()
        elif action_name == "Remove assignment":
            section = self.page.locator(".form-assignments:visible")
            row = section.locator('[data-user="Administrator"]:visible')
            row.hover()
            row.locator(".remove-btn").click()
        elif action_name in {"Duplicate", "Delete", "Print", "Reload", "Email", "Copy to Clipboard"}:
            if self.route() != f"/app/item/{self.fixture['document']}":
                raise ActionError("Document actions require the disposable Item")
            if action_name == "Print":
                icon = self.page.locator('.form-print :is(button, a):visible').first
                if icon.count():
                    icon.click()
                    return
            if action_name == "Duplicate":
                self.page.locator(".page-head:visible").get_by_role("button", name="Duplicate", exact=True).click()
                return
            self.click_control("Document actions")
            self.page.get_by_text(re.compile("^" + re.escape(action_name) + r"(?:\s|$)")).filter(visible=True).last.click()
        else:
            raise ActionError(f"No Desk action mapped to {action_name}")

    def is_new_delivery_note(self):
        return self.route().startswith("/app/delivery-note/new-")

    def close_delivery_note_dashboard_error(self):
        # The seeded Desk raises a dashboard filter error on this route. The dialog
        # is independent of draft save and does not change the document.
        dialog = self.page.get_by_role("dialog").filter(has_text="Invalid expression set in filter account")
        if dialog.count() and dialog.first.is_visible():
            dialog.first.locator(".btn-close, .btn-modal-close").first.click()

    def add_tag(self, tag):
        section = self.page.locator(".form-tags:visible")
        section.locator(".add-tags-btn").click()
        field = section.locator("input:visible").first
        field.fill(tag)
        field.press("Enter")

    def add_comment(self, text):
        comment = self.page.locator(".comment-box:visible")
        comment.locator('[contenteditable="true"]').fill(text)
        comment.get_by_role("button", name="Comment", exact=True).click()

    def assign_to(self, user):
        self.page.locator(".form-assignments:visible .add-assignment-btn").click()
        modal = self.page.locator(".modal:visible")
        if user == self.credentials.user:
            modal.locator('input[data-fieldname="assign_to_me"]').check()
        else:
            modal.locator('.frappe-control[data-fieldname="assign_to"] input:visible').fill(user)
            modal.locator(".awesomplete li").filter(has_text=re.compile(r"\b" + re.escape(user) + r"\b")).first.click()
        modal.get_by_role("button", name="Add", exact=True).click()

    def back(self):
        self.page.go_back()

    def forward(self):
        self.page.go_forward()

    def route(self):
        return desk_route(self.page.url)

    def title(self):
        title = self.page.locator(".page-head:visible .title-text:visible").first
        return title.inner_text() if title.count() else self.page.title()

    def breadcrumb(self):
        return self.page.locator(".page-head:visible a.es-breadcrumbs__item, #navbar-breadcrumbs a:visible").all_inner_texts()

    def feedback(self, value):
        scope = ".page-head:visible" if value == "Not Saved" else ".es-toast__message:visible, .modal-body:visible"
        return self.page.locator(scope).get_by_text(value, exact=True).first.is_visible()

    def screenshot(self, path):
        self.page.screenshot(path=str(path), animations="disabled", timeout=7000)

    def header(self, path):
        self.page.evaluate("window.scrollTo(0, 0)")
        area = self.page.locator(".page-head:visible .page-head-content").first.bounding_box()
        if not area:
            raise ActionError("Desk form header is not visible")
        self.screenshot(path)
        return (area["x"], area["y"], area["x"] + area["width"], area["y"] + area["height"])
