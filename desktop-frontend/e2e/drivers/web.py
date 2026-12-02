"""Drive stock ERPNext Desk in Microsoft Edge through Playwright."""

import re
from urllib.parse import unquote, urlsplit

from drivers import ActionError


class WebDriver:
    def __init__(self, credentials, context, viewport, headed=False):
        from playwright.sync_api import sync_playwright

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
            response = session.request.post("/api/method/login", form={
                "usr": credentials.user, "pwd": credentials.password,
            }, timeout=15000)
            if not response.ok:
                raise ActionError(f"Desk login returned HTTP {response.status}")
            self.page = session.new_page()
            self.page.set_default_timeout(7000)
        except BaseException:
            self.close()
            raise

    def close(self):
        self.playwright.stop()

    def open_route(self, route):
        response = self.page.goto(route, wait_until="domcontentloaded", timeout=20000)
        if response is not None and not response.ok:
            raise ActionError(f"Desk navigation returned HTTP {response.status}")
        self.page.locator(".page-head:visible").first.wait_for()

    def click_sidebar(self, label):
        sidebar = self.page.locator(".desk-sidebar:visible, .standard-sidebar:visible, .body-sidebar:visible")
        workspace_link = self.page.locator(f'a[href="/app/{label.lower().replace(" ", "-")}"]:visible')
        sidebar.get_by_text(label, exact=True).or_(workspace_link).first.click()

    def click_breadcrumb(self, index):
        self.page.locator("#navbar-breadcrumbs a:visible").nth(index).click()

    def open_list_row(self, index, name=None):
        rows = self.page.locator(".list-row-container:visible a[data-doctype='Item']")
        target = rows.nth(index) if name is None else rows.get_by_text(name, exact=True)
        if name is None and target.get_attribute("data-name") != self.fixture["document"]:
            raise ActionError("List interaction requires the disposable Item")
        if name is not None:
            if name != self.fixture["document"]:
                raise ActionError("List interaction requires the disposable Item")
            target = self.page.locator(f'.list-row-container:visible a[data-name="{name}"]').first
        target.click()

    def set_field(self, field, value):
        if self.route() != f"/app/item/{self.fixture['document']}":
            raise ActionError("Field edits require the disposable Item")
        control = self.page.locator(f'.frappe-control[data-fieldname="{field}"]:visible')
        editor = control.locator('[contenteditable="true"], textarea, input:not([type="hidden"])').first
        editor.click()
        editor.press("Control+a")
        self.page.keyboard.insert_text(value)
        editor.press("Tab")

    def press(self, keys):
        self.page.keyboard.press(keys)

    def click_action(self, action):
        if action == "Save":
            self.page.locator(".page-head:visible").get_by_role("button", name="Save", exact=True).click()
        elif action == "Remove tag":
            tag = self.page.locator(".form-tags:visible").get_by_text("e2e-test", exact=True)
            tag.hover()
            tag.locator("..").locator(".remove-tag, .tag-remove, .remove-btn, .close").first.click()
        elif action == "Delete comment":
            timeline = self.page.locator(".timeline-item:visible").filter(has_text=self.fixture["comment"])
            timeline.hover()
            timeline.locator(".dropdown-toggle, [data-toggle='dropdown']").first.click()
            timeline.get_by_text("Delete", exact=True).click()
            self.page.locator(".modal:visible").get_by_role("button", name="Yes", exact=True).click()
        elif action == "Remove assignment":
            self.page.locator(".form-assignments:visible .assignments .avatar-group").first.click()
            self.page.locator('.modal:visible [data-user="Administrator"] .remove-btn').click()
        else:
            raise ActionError(f"No Desk action mapped to {action}")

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
        return unquote(urlsplit(self.page.url).path).rstrip("/")

    def title(self):
        title = self.page.locator(".page-head:visible .title-text:visible").first
        return title.inner_text() if title.count() else ""

    def breadcrumb(self):
        return self.page.locator("#navbar-breadcrumbs a:visible").all_inner_texts()

    def feedback(self, value):
        scope = ".page-head:visible" if value == "Not Saved" else ".desk-alert, .toast, .alert-message"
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
