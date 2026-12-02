"""Drive stock ERPNext Desk in Microsoft Edge through Playwright."""

import re
import time
from urllib.parse import unquote, urlsplit

from drivers import ActionError, SetupError


def desk_route(url):
    path = unquote(urlsplit(url).path).rstrip("/")
    parts = path.split("/")[1:]
    if parts and parts[0] == "desk":
        parts[0] = "app"
        if parts[1:3] in (["stock", "item"], ["selling", "customer"], ["selling", "sales-order"]):
            parts.pop(1)
        if parts[1:] == ["selling", "home"]:
            parts.pop()
    return "/" + "/".join(parts)


class WebDriver:
    def __init__(self, credentials, context, viewport, headed=False):
        from playwright.sync_api import Error, TimeoutError, sync_playwright

        self.playwright_error = Error
        self.timeout_error = TimeoutError
        self.credentials = credentials
        self.fixture = context
        self.playwright = sync_playwright().start()
        try:
            self.browser = self.playwright.chromium.launch(channel="msedge", headless=not headed)
            session = self.browser.new_context(
                base_url=credentials.url,
                viewport={"width": viewport[0], "height": viewport[1]},
                device_scale_factor=1, color_scheme="light", reduced_motion="reduce",
            )
            for attempt in range(3):
                try:
                    response = session.request.post("/api/method/login", form={
                        "usr": credentials.user, "pwd": credentials.password,
                    }, timeout=30000)
                except Exception as error:
                    raise ActionError(f"Desk login request failed ({type(error).__name__})") from None
                if response.status != 429:
                    break
                time.sleep(2 * (attempt + 1))
            if not response.ok:
                raise ActionError(f"Desk login returned HTTP {response.status}")
            self.page = session.new_page()
            self.page.set_default_timeout(7000)
            self.page.route(credentials.url + "/api/method/**", self.retry_busy_request)
        except BaseException:
            self.close()
            raise

    def close(self):
        try:
            try:
                if hasattr(self, "page") and not self.page.is_closed():
                    self.page.unroute_all(behavior="ignoreErrors")
            finally:
                if hasattr(self, "browser"):
                    self.browser.close()
        finally:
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
                route.fulfill(response=response)
                return
            response.dispose()
            time.sleep(0.16 * (attempt + 1))

    def open_route(self, route):
        if route == "/app/item" or route.startswith("/app/item/"):
            route = "/desk/stock" + route.removeprefix("/app")
        elif route == "/app/customer" or route.startswith("/app/customer/"):
            route = "/desk/selling" + route.removeprefix("/app")
        elif route.startswith("/app/sales-order/"):
            route = "/desk/selling" + route.removeprefix("/app")
        for attempt in range(5):
            try:
                response = self.page.goto(route, wait_until="commit", timeout=20000)
                if response is not None and response.status == 429:
                    if attempt == 4:
                        raise SetupError("Desk navigation remained rate-limited after five attempts")
                    time.sleep(min(3 * (2 ** attempt), 15))
                    continue
                if response is not None and not response.ok:
                    raise ActionError(f"Desk navigation returned HTTP {response.status}")
                self.page.locator(".page-head:visible").first.wait_for(timeout=12000)
                return
            except self.playwright_error as error:
                if attempt == 4 or not (isinstance(error, self.timeout_error) or "net::ERR_ABORTED" in str(error)):
                    raise
                time.sleep(0.35)

    def click_sidebar(self, label):
        sidebar = self.page.locator("#desk-dock:visible")
        sidebar.get_by_role("button", name=label, exact=True).click()

    def click_breadcrumb(self, index):
        self.page.locator(".page-head:visible a.es-breadcrumbs__item, #navbar-breadcrumbs a:visible").nth(index).click()

    def open_list_row(self, index, name=None):
        rows = self.page.locator(".list-row-container:visible a[data-doctype='Item']")
        target = rows.nth(index) if name is None else self.page.locator(
            f'.list-row-container:visible a[data-name="{name}"]'
        ).first
        if target.get_attribute("data-name") != self.fixture["document"]:
            raise ActionError("List interaction requires the disposable Item")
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
        if self.route() != f"/app/item/{self.fixture['document']}":
            raise ActionError("Link edits require the disposable Item")
        control = self.form_field(field)
        editor = control.locator("input:visible").first
        editor.fill(query)
        if choice is not None:
            self.page.get_by_text(choice, exact=True).filter(visible=True).last.click()

    def control_shown(self, label):
        text = self.page.get_by_text(label, exact=True).or_(
            self.page.get_by_role("textbox", name=label, exact=True),
        )
        return any(node.is_visible() for node in text.all())

    def grid_action(self, table, label, operation, row=1, field=None, value=None):
        if self.route() not in {f"/app/item/{self.fixture['document']}",
                                f"/app/sales-order/{self.fixture.get('order')}"}:
            raise ActionError("Grid edits require a disposable fixture")
        grid = self.form_field(table)
        if operation == "add":
            grid.locator(".grid-add-row:visible").first.click()
            open_editor = self.page.get_by_text(re.compile(r"^Editing Row #"))
            if open_editor.first.is_visible():
                self.page.keyboard.press("Escape")
                open_editor.first.wait_for(state="hidden")
            return
        entry = grid.locator(f'.grid-row[data-idx="{row}"]:visible').first
        if operation == "inline":
            cell = entry.locator(f'.grid-static-col[data-fieldname="{field}"]').first
            cell.click()
            editor = entry.locator(f'input[data-fieldname="{field}"]:visible').first
            editor.fill(value)
            editor.press("Tab")
        elif operation == "move_up":
            previous = grid.locator(f'.grid-row[data-idx="{row - 1}"]:visible').first
            entry.locator(".row-index").first.drag_to(previous.locator(".row-index").first)
        else:
            entry.locator(".btn-open-row:visible").first.click()
            editor = self.page.get_by_text(f"Editing Row #{row}", exact=True).filter(visible=True).first
            editor.wait_for()
            if operation == "delete":
                self.page.get_by_role("button", name="Delete", exact=True).filter(visible=True).first.click()
            elif operation == "open":
                self.page.keyboard.press("Escape")
                editor.wait_for(state="hidden")
            else:
                raise ActionError(f"Unknown grid operation {operation}")

    def click_control(self, label, scope=None):
        if scope == "connection":
            self.page.locator(f'.document-link-badge[data-doctype="{label}"]:visible .badge-link').click()
        elif label == "Document actions":
            self.page.locator(".page-head:visible .menu-btn-group button").first.click()
        elif label == "Close Quick Entry":
            self.page.locator(".modal:visible .modal-header .btn-modal-close").first.click()
        elif label == "Close Email":
            self.page.locator(".modal:visible .modal-header .btn-modal-close").first.click()
        else:
            button = self.page.get_by_role("button", name=label, exact=True)
            if button.count():
                button.first.click()
            else:
                self.page.get_by_text(label, exact=True).first.click()

    def press(self, keys):
        self.page.keyboard.press(keys)

    def click_action(self, action_name):
        if action_name == "Save":
            self.page.locator(".page-head:visible").get_by_role("button", name="Save", exact=True).click()
        elif action_name in {"Submit", "Cancel", "Amend"}:
            order = self.fixture.get("order", "")
            if not order.startswith("e2e-") or self.route() != f"/app/sales-order/{order}":
                raise ActionError("Lifecycle actions require the disposable Sales Order")
            self.page.locator(".page-head:visible").get_by_role("button", name=action_name, exact=True).click()
        elif action_name == "Remove tag":
            row = self.page.locator(".form-tags:visible .form-tag-row").filter(
                has=self.page.get_by_text("e2e-test", exact=True)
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
        scope = ".page-head:visible" if value == "Not Saved" else ".es-toast__message"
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
