"""Drive the native Desk through the Slint MCP server in our child process."""

import base64
import ctypes
from ctypes import wintypes
import json
import os
import re
import socket
import subprocess
from tempfile import TemporaryDirectory
import time
from http.client import HTTPConnection, HTTPException
from urllib.error import URLError
from urllib.parse import quote, unquote

from drivers import PAGE_SLUGS, ActionError, SetupError, canonical_route, desk_slug, numeric_value, route_parts, until


class Mcp:
    def __init__(self, port):
        # Keep the connection used for initialization. Reconnecting for every
        # tool call can stall before Slint sends HTTP headers under parallel load.
        self.connection = HTTPConnection("127.0.0.1", port)
        self.sequence = 0
        self.session = None

    def close(self):
        self.connection.close()

    def rpc(self, method, params, notification=False):
        self.sequence += 1
        payload = {"jsonrpc": "2.0", "method": method, "params": params}
        if not notification:
            payload["id"] = self.sequence
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        tool = params.get("name") if method == "tools/call" else None
        interactive = {"click_element", "dispatch_key_event", "drag_element", "invoke_accessibility_action"}
        timeout = 12 if tool in interactive else 3
        self.connection.timeout = timeout
        if self.connection.sock is not None:
            self.connection.sock.settimeout(timeout)
        try:
            self.connection.request("POST", "/mcp", json.dumps(payload).encode(), headers)
            with self.connection.getresponse() as response:
                body = response.read().decode()
                if response.status not in {200, 202}:
                    raise ActionError(f"Slint MCP {tool or method}: HTTP {response.status}")
                self.session = response.headers.get("Mcp-Session-Id", self.session)
                event_stream = "text/event-stream" in response.headers.get("Content-Type", "")
        except TimeoutError as error:
            self.close()
            raise TimeoutError(f"Slint MCP {tool or method} timed out") from error
        except (HTTPException, OSError):
            self.close()
            raise
        if notification:
            return None
        if event_stream:
            body = "\n".join(line[5:].strip() for line in body.splitlines() if line.startswith("data:"))
        reply = json.loads(body)
        if "error" in reply:
            raise ActionError(f"Slint MCP {method}: {reply['error']['message']}")
        return reply["result"]

    def initialize(self):
        self.rpc("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "khitmee-desktop-e2e", "version": "1.0"},
        })
        self.rpc("notifications/initialized", {}, notification=True)
        return True

    def call(self, name, **arguments):
        result = self.rpc("tools/call", {"name": name, "arguments": arguments})
        if result.get("isError"):
            message = next((entry["text"] for entry in result["content"] if entry["type"] == "text"), "")
            raise ActionError(f"Slint MCP {name}: {message}")
        return result

    def data(self, tool, **arguments):
        result = self.call(tool, **arguments)
        if "structuredContent" in result:
            return result["structuredContent"]
        return json.loads(next(entry["text"] for entry in result["content"] if entry["type"] == "text"))


KEYS = {
    "Control": "\x11", "Alt": "\x12", "Shift": "\x10", "Enter": "\n",
    "Escape": "\x1b", "Tab": "\t", "Backspace": "\x08",
    "ArrowUp": "\uf700", "ArrowDown": "\uf701",
    "ArrowLeft": "\uf702", "ArrowRight": "\uf703",
}


def label(element):
    return element.get("accessibleLabel") or ""


def list_row_document(element):
    for prop in element.get("testableProperties", ()):
        if prop["name"] == "test-document-name":
            return prop["value"]
    if element.get("accessibleRole") == "ListItem":
        return label(element)
    return ""


def element_types(element):
    return {
        part for entry in element.get("typeNamesAndIds", [])
        for part in ([entry] if isinstance(entry, str) else [entry.get("typeName"), entry.get("id")])
        if part
    }


def stale_element(error):
    message = str(error)
    return "element that was destroyed" in message or "Invalid element handle" in message


ACRONYMS = {
    "api": "API", "bom": "BOM", "crm": "CRM", "gl": "GL", "gst": "GST",
    "hr": "HR", "irs": "IRS", "otp": "OTP", "pos": "POS", "uom": "UOM",
    "todo": "ToDo", "vat": "VAT",
}

WORKSPACE_SLUGS = {
    "accounting", "accounts", "buying", "crm", "home", "hr", "manufacturing",
    "payroll", "projects", "quality-management", "selling", "setup", "stock", "support",
}

PAYMENT_RECONCILIATION = "Payment Reconciliation"

VIEW_SCREENS = {
    "calendar": "calendar",
    "dashboard": "dashboard",
    "kanban": "kanban",
    "report": "frappe-report",
    "tree": "frappe-tree",
}


def humanize_slug(value):
    words = value.replace("-", " ").split()
    return " ".join(ACRONYMS.get(word.casefold(), word.capitalize()) for word in words)


def field_label(field):
    return humanize_slug(field.replace("_", "-"))


def launch_environment(route):
    """Map a shared Desk route onto the native app's startup environment."""
    parts = route_parts(canonical_route(route))
    env = {"screen": "workspace", "doctype": "", "document": "", "report": ""}
    if not parts:
        return env
    if parts[0] == "query-report" and len(parts) >= 2:
        env.update(screen="report", report="/".join(parts[1:]))
        return env
    if parts[0] == "print" and len(parts) >= 3:
        env.update(screen="print", doctype=humanize_slug(parts[1]), document="/".join(parts[2:]))
        return env

    slug = parts[0]
    if len(parts) == 1 and slug in WORKSPACE_SLUGS | PAGE_SLUGS:
        return {**env, "route": canonical_route(route)}
    doctype = humanize_slug(slug)
    env["doctype"] = doctype
    if len(parts) >= 3 and parts[1] == "view":
        view = parts[2]
        env["screen"] = VIEW_SCREENS.get(view, "frappe-list")
        if view == "kanban" and len(parts) > 3:
            env["route"] = canonical_route(route)
    elif len(parts) >= 2:
        env["screen"] = "frappe-form"
        if parts[1] == "new":
            env["new_route"] = canonical_route(route)
        else:
            env["document"] = "/".join(parts[1:])
    elif len(parts) == 1 and slug not in WORKSPACE_SLUGS:
        env["screen"] = "frappe-list"
    return env


def type_names(tree):
    return {name for element in tree for name in element_types(element)}


MCP_TRANSIENT_ERRORS = (HTTPException, OSError, TimeoutError, URLError)
LAUNCH_RETRYABLE_FRAGMENTS = (
    "Slint MCP",
    "authenticated window",
    "test-process window",
    "Native process exited",
    "Native viewport",
    "Desk did not become visible",
)
AUTHENTICATED_SIDEBAR_LABELS = {
    "accounting", "accounts", "buying", "crm", "hr", "manufacturing", "payroll",
    "projects", "quality management", "selling", "setup", "stock", "support",
}
WINDOW_POLL_ERRORS = (ActionError, HTTPException, OSError, TimeoutError, URLError)


def retryable_launch_setup(message):
    return any(fragment in message for fragment in LAUNCH_RETRYABLE_FRAGMENTS)


def connect_mcp(port, process, timeout=20):
    deadline = time.monotonic() + timeout
    delay = 0.05
    while True:
        if process.poll() is not None:
            raise SetupError(f"Native process exited with code {process.returncode}")
        client = Mcp(port)
        try:
            client.initialize()
            return client
        except MCP_TRANSIENT_ERRORS as error:
            client.close()
            if time.monotonic() >= deadline:
                raise SetupError(f"Native Slint MCP did not initialize: {type(error).__name__}") from error
            time.sleep(delay)
            delay = min(delay * 2, 0.5)
        except Exception:
            client.close()
            raise


class NativeDriver:
    def __init__(self, credentials, executable, context, viewport=(1366, 768)):
        self.credentials = credentials
        self.executable = executable
        self.context = context
        self.viewport = viewport
        self.process = None
        self.mcp = None
        self.builder_heading = ""
        self.scratch = None

    def close(self):
        if self.mcp is not None:
            self.mcp.close()
            self.mcp = None
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=8)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=4)
        self.process = None
        if self.scratch is not None:
            self.scratch.cleanup()
            self.scratch = None

    def open_route(self, route):
        launch = launch_environment(route)
        fixtures = set(self.context.get("fixtures", {}).values())
        fixtures.add(self.context.get("document"))
        reconciliation = launch["screen"] == "frappe-form" and (
            launch["doctype"] == launch["document"] == PAYMENT_RECONCILIATION
        )
        if launch["document"] and launch["document"] not in fixtures and not reconciliation:
            raise ActionError("Native form launch requires a disposable fixture document")
        self.builder_heading = (
            f"Report: {launch['doctype']}" if launch["screen"] == "frappe-report" else ""
        )
        launch_retries = 0
        for attempt in range(5):
            try:
                self.launch(launch)
                if not until(self.desk_ready, timeout=25):
                    raise SetupError("Native Desk did not become visible after sign-in")
                return
            except SetupError as error:
                message = str(error)
                rate_limited = "sign-in returned HTTP 429" in message
                retry_launch = retryable_launch_setup(message) and launch_retries == 0
                if rate_limited and attempt < 4:
                    delay = min(2.0 ** attempt, 10.0)
                elif retry_launch and attempt < 4:
                    launch_retries += 1
                    delay = 1.0
                else:
                    raise
                self.close()
                time.sleep(delay)
            except Exception as error:
                raise SetupError(f"Native launch failed: {error}") from error

    def launch(self, launch):
        self.close()
        if not self.executable.is_file():
            raise SetupError(f"Native executable not found: {self.executable}")
        with socket.socket() as reserved:
            reserved.bind(("127.0.0.1", 0))
            port = reserved.getsockname()[1]
        self.scratch = TemporaryDirectory(prefix="khitmee-desk-e2e-")
        env = {
            **os.environ, "KHITMEE_ERP_URL": self.credentials.url,
            "KHITMEE_ERP_USER": self.credentials.user, "KHITMEE_ERP_PASS": self.credentials.password,
            "KHITMEE_INITIAL_SCREEN": launch["screen"], "SLINT_MCP_PORT": str(port),
            "SLINT_EMIT_DEBUG_INFO": "1", "SLINT_SCALE_FACTOR": "1",
            "KHITMEE_ALLOW_MULTIPLE_INSTANCES": "1",
            "KHITMEE_STATE_DIR": self.scratch.name,
            "APPDATA": os.path.join(self.scratch.name, "appdata"),
        }
        route = launch.get("route") or launch.get("new_route")
        if route:
            env.pop("KHITMEE_INITIAL_SCREEN", None)
        if launch["doctype"]:
            env["KHITMEE_FRAPPE_DOCTYPE"] = launch["doctype"]
        if launch["document"]:
            env["KHITMEE_FRAPPE_DOCUMENT"] = launch["document"]
        if launch["report"]:
            env["KHITMEE_REPORT_NAME"] = launch["report"]
        argv = [str(self.executable)]
        if route:
            argv.append(quote(route, safe="/?=&"))
        try:
            self.process = subprocess.Popen(
                argv, env=env, cwd=self.executable.parent,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
        except OSError as error:
            self.close()
            raise SetupError(f"Native executable could not start: {error}") from error
        self.mcp = connect_mcp(port, self.process)
        self.window = self.wait_for_authenticated_window(timeout=25)
        if self.window is None:
            raise SetupError("Native app did not expose an authenticated window via Slint MCP")
        self.resize()

    def window_tree(self, window):
        properties = self.mcp.data("get_window_properties", windowHandle=window)
        root = properties["rootElementHandle"]
        result = self.mcp.data("get_element_tree", elementHandle=root, maxElements=1000)
        elements = result["elements"]
        if result.get("truncated"):
            # A wide list can exhaust MCP's traversal budget before the shell
            # or the Quick Entry overlay. Read those subtrees directly.
            subtrees = self.mcp.data(
                "find_elements_by_id", windowHandle=window, elementsId="AppWindow::shell-chrome",
            ).get("elementHandles", [])
            subtrees += self.mcp.data(
                "query_element_descendants", elementHandle=root, findAll=True,
                queryStack=[{"matchElementTypeName": "FrappeQuickEntryDialog"}],
            ).get("elementHandles", [])
            seen = {json.dumps(element["handle"], sort_keys=True) for element in elements}
            for subtree in subtrees:
                branch = self.mcp.data("get_element_tree", elementHandle=subtree, maxElements=1000)
                for element in branch["elements"]:
                    handle = json.dumps(element["handle"], sort_keys=True)
                    if handle not in seen:
                        seen.add(handle)
                        elements.append(element)
        return elements

    def window_authenticated(self, window):
        try:
            tree = self.window_tree(window)
        except WINDOW_POLL_ERRORS:
            return False
        labels = {label(element).strip() for element in tree}
        buttons = {label(element) for element in tree if element.get("accessibleRole") == "Button"}
        if "Login" in buttons:
            self.check_login_failure(tree)
            return False
        if "Guest" in labels:
            return False
        user = self.credentials.user.strip().casefold() if self.credentials else ""
        if user and any(value.casefold() == user for value in labels):
            return True
        if {value.casefold() for value in labels} & AUTHENTICATED_SIDEBAR_LABELS:
            return True
        # Frappe 16 sidebars are per module (Build, Website, ...) and print views hide the
        # sidebar, so fall back to the app's own signed-in Desk flag instead of a label list.
        try:
            root = self.mcp.data("get_window_properties", windowHandle=window)["rootElementHandle"]
            properties = self.mcp.data("get_element_properties", elementHandle=root)
            return any(prop["name"].replace("_", "-") == "test-desk-sidebar-loaded" and prop["value"] is True
                       for prop in properties.get("testableProperties", []))
        except WINDOW_POLL_ERRORS:
            return False

    def wait_for_authenticated_window(self, timeout=25):
        deadline = time.monotonic() + timeout
        delay = 0.1
        while True:
            if self.process.poll() is not None:
                raise SetupError(f"Native process exited with code {self.process.returncode}")
            try:
                windows = self.mcp.data("list_windows")["windowHandles"]
            except WINDOW_POLL_ERRORS:
                windows = []
            for window in windows:
                if self.window_authenticated(window):
                    return window
            if time.monotonic() >= deadline:
                return None
            time.sleep(delay)
            delay = min(delay * 1.5, 0.5)

    def desk_ready(self):
        try:
            tree = self.tree()
        except WINDOW_POLL_ERRORS:
            return False
        buttons = {label(element) for element in tree if element.get("accessibleRole") == "Button"}
        views = type_names(tree)
        # Report and print pages provide their own Desk headers, without the
        # shell's Back button.
        if "Back" in buttons or views.intersection({"FrappeReportView", "FrappePrintPreviewView"}):
            if self.builder_heading:
                labels = {label(element) for element in tree}
                error = next((text for text in labels if text.startswith("Failed to run report:")), None)
                if error:
                    raise ActionError(error)
                return self.builder_heading in labels and "Running report..." not in labels
            return True
        if "Login" in buttons:
            self.check_login_failure(tree)
        return False

    @staticmethod
    def check_login_failure(tree):
        for element in tree:
            failure = re.match(r"HTTP (\d{3})\b", label(element))
            if failure:
                raise SetupError(f"Native Desk sign-in returned HTTP {failure[1]}")

    def window_properties(self):
        return self.mcp.data("get_window_properties", windowHandle=self.window)

    def resize(self):
        if os.name != "nt":
            raise ActionError("The Slint test executable requires Windows")
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        handles = []
        mcp_size = self.window_properties()["size"]

        @callback_type
        def window_for_child(hwnd, _unused):
            pid = wintypes.DWORD()
            rect = wintypes.RECT()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            if (pid.value == self.process.pid and user32.IsWindowVisible(hwnd)
                    and user32.GetClientRect(hwnd, ctypes.byref(rect))
                    and rect.right == mcp_size["width"] and rect.bottom == mcp_size["height"]):
                handles.append(hwnd)
            return True

        user32.EnumWindows(window_for_child, 0)
        if len(handles) != 1:
            raise ActionError(f"Expected one test-process window matching Slint dimensions, found {len(handles)}")
        hwnd = wintypes.HWND(handles[0])
        outer, client = wintypes.RECT(), wintypes.RECT()
        if not user32.GetWindowRect(hwnd, ctypes.byref(outer)) or not user32.GetClientRect(hwnd, ctypes.byref(client)):
            raise ctypes.WinError(ctypes.get_last_error())
        width = self.viewport[0] + outer.right - outer.left - client.right
        height = self.viewport[1] + outer.bottom - outer.top - client.bottom
        if not user32.SetWindowPos(hwnd, None, 0, 0, width, height, 0x0016):
            raise ctypes.WinError(ctypes.get_last_error())
        actual = until(lambda: self.window_properties()["size"],
                       lambda size: (size["width"], size["height"]) == self.viewport, timeout=4)
        if (actual["width"], actual["height"]) != self.viewport:
            raise ActionError(f"Native viewport is {actual}, expected {self.viewport}")

    def tree(self):
        return self.window_tree(self.window)

    def find(self, pattern, role=None, timeout=7):
        candidates = []

        def matches():
            candidates[:] = [element for element in self.tree() if re.fullmatch(pattern, label(element))]
            return next((element for element in candidates
                         if role is None or (element.get("accessibleRole") or "").casefold() == role.casefold()), None)

        element = until(matches, timeout=timeout)
        if element is None:
            roles = sorted({element.get("accessibleRole", "unlabelled role") for element in candidates})
            raise ActionError(f"No {role or 'element'} matching {pattern!r} in native window"
                              + (f" (matching labels exposed as {', '.join(roles)})" if roles else ""))
        return element

    def click(self, element):
        self.mcp.call("click_element", elementHandle=element["handle"])

    def named_controls(self, name):
        root = self.window_properties()["rootElementHandle"]
        handles = self.mcp.data(
            "query_element_descendants", elementHandle=root, findAll=True,
            queryStack=[{"matchElementAccessibleLabel": name}],
        ).get("elementHandles", [])
        for handle in handles:
            try:
                properties = self.mcp.data("get_element_properties", elementHandle=handle)
            except ActionError as error:
                if not stale_element(error):
                    raise
                continue
            yield {**properties, "handle": handle}

    def named_action(self, name, roles, timeout=7, *, require_enabled=False):
        allowed_roles = {role.casefold() for role in roles}
        element = until(lambda: next(
            (item for item in self.named_controls(name)
             if (item.get("accessibleRole") or "").casefold() in allowed_roles and item.get("accessibleEnabled") is not False
             and (not require_enabled or item.get("accessibleEnabled") is True)
             and item.get("computedOpacity") != 0
             and item.get("size", {}).get("width") and item.get("size", {}).get("height")),
            None,
        ), timeout=timeout)
        if element is None:
            raise ActionError(f"No enabled native action named {name!r}")
        return element

    def click_current(self, locate, *, activate_roles=()):
        # Form metadata and enrichment can replace a delegate between lookup
        # and click. Retry only when MCP rejected the handle before dispatch.
        for attempt in range(3):
            try:
                element = locate()
                if element.get("accessibleRole") in activate_roles:
                    self.mcp.call("invoke_accessibility_action", elementHandle=element["handle"], action="Default_")
                else:
                    self.click(element)
                return
            except ActionError as error:
                if attempt == 2 or not stale_element(error):
                    raise

    def click_sidebar(self, label):
        self.click(self.find(re.escape(label), "Button"))

    def toggle_sidebar_section(self, label):
        self.click(self.find(re.escape(label) + r", (expanded|collapsed)", "Button"))

    def sidebar_elements(self, name):
        handles = self.mcp.data(
            "find_elements_by_id", windowHandle=self.window, elementsId=f"DeskNavigation::{name}",
        )["elementHandles"]
        return [self.mcp.data("get_element_properties", elementHandle=handle) for handle in handles]

    def sidebar_snapshot(self):
        def properties(element):
            return {prop["name"].replace("_", "-").removeprefix("test-"): prop["value"]
                    for prop in element["testableProperties"]}

        panels = self.sidebar_elements("module-panel")
        if not panels:
            return None
        header = properties(panels[0])
        rows = sorted(map(properties, self.sidebar_elements("module-row")), key=lambda row: row["order"])
        for row in rows:
            del row["order"]
        return {**header, "rows": rows}

    def sidebar_region(self, path):
        panel = self.sidebar_elements("module-panel")[0]
        origin, size = panel["absolutePosition"], panel["size"]
        self.screenshot(path)
        top = origin.get("y", 0)
        return 0, top, origin.get("x", 0) + size["width"], top + size["height"]

    def click_breadcrumb(self, index):
        crumb = self.form_breadcrumb(self.tree()) if index == 0 else None
        if crumb:
            self.click(crumb)
            return
        breadcrumb = self.breadcrumb()
        self.click(next(element for element in self.tree()
                        if element_types(element) & {"WorkspaceBreadcrumb", "AppShell::doctype-breadcrumb"}
                        and label(element) == breadcrumb[index]))

    def open_list_row(self, index=0, name=None):
        if name is None:
            rows = until(lambda: [element for element in self.tree()
                                  if list_row_document(element)])
            if index >= len(rows):
                raise ActionError(f"List has {len(rows)} accessible rows")
            name = list_row_document(rows[index])
        fixtures = {self.context.get("document"), *self.context.get("fixtures", {}).values()}
        if name not in fixtures:
            raise ActionError("List interaction requires a disposable fixture document")
        def find_row():
            row = until(lambda: next(
                (element for element in self.tree() if list_row_document(element) == name), None,
            ))
            if row is None:
                raise ActionError("Native list does not show the requested document")
            return row

        self.click_current(find_row)

    def key(self, text, event_type="PressAndRelease"):
        self.mcp.call("dispatch_key_event", windowHandle=self.window, text=text, eventType=event_type)

    def press(self, keys):
        *modifiers, last = keys.split("+")
        pressed = []
        try:
            for modifier in modifiers:
                text = KEYS[modifier]
                self.key(text, "Press")
                pressed.append(text)
            self.key(KEYS.get(last, last))
        finally:
            for text in reversed(pressed):
                self.key(text, "Release")

    def form_control(self, name, role, *, needs_value=False, require_enabled=False, name_pattern=None):
        def body():
            handles = []
            # Current Desk forms expose body-scroll; earlier builds named it form-scroll.
            for element_id in ("FrappeFormView::body-scroll", "FrappeFormView::form-scroll"):
                handles = self.mcp.data(
                    "find_elements_by_id", windowHandle=self.window, elementsId=element_id,
                ).get("elementHandles", [])
                if handles:
                    break
            if handles:
                try:
                    return self.mcp.data("get_element_properties", elementHandle=handles[0])
                except ActionError as error:
                    if not stale_element(error):
                        raise

        viewport = until(body)
        if viewport is None:
            raise ActionError("Native form did not expose its scrollable body")
        pos, size = viewport["absolutePosition"], viewport["size"]
        cursor = {"x": pos["x"] + size["width"] / 2, "y": pos["y"] + size["height"] / 2}
        deadline = time.monotonic() + 7
        expected_role = role.casefold()
        attempt = 0
        while time.monotonic() < deadline:
            delta = 10000 if attempt % 14 == 0 else -max(80, size["height"] * 0.75)
            controls = self.named_controls(name) if name_pattern is None else (
                element for element in self.tree() if name_pattern.fullmatch(element.get("accessibleLabel") or "")
            )
            for element in controls:
                if (element.get("accessibleRole") or "").casefold() != expected_role or element.get("accessibleEnabled") is False:
                    continue
                if require_enabled and element.get("accessibleEnabled") is not True:
                    continue
                if needs_value and not element.get("accessibleValue"):
                    continue
                dimensions, location = element["size"], element["absolutePosition"]
                if not dimensions["width"] or not dimensions["height"] or element.get("computedOpacity") == 0:
                    continue
                center_x = location["x"] + dimensions["width"] / 2
                center_y = location["y"] + dimensions["height"] / 2
                if pos["x"] <= center_x < pos["x"] + size["width"] and pos["y"] <= center_y < pos["y"] + size["height"]:
                    return element
                delta = cursor["y"] - center_y
            self.mcp.call("dispatch_pointer_scroll", windowHandle=self.window,
                          position=cursor, deltaX=0, deltaY=delta)
            attempt += 1
            time.sleep(0.12)
        raise ActionError(f"No visible native form {role} matching {name!r} after scrolling")

    def click_form_control(self, name, role):
        self.click_current(lambda: self.form_control(name, role))

    def input(self, pattern, value, *, body=False):
        def locate():
            return self.form_control(pattern, "TextInput") if body else self.find(pattern, "TextInput")

        # Send the same keys as a Desk user so Slint emits the edited callbacks.
        # A form refresh can move focus between Ctrl+A and the text event.
        for _ in range(2):
            self.click_current(locate)
            self.press("Control+a")
            self.key(value if value else KEYS["Backspace"])
            actual = locate().get("accessibleValue")
            if actual == value:
                return
        raise ActionError(f"Native input {pattern!r} holds {actual!r}, expected {value!r}")

    def set_field(self, field, value):
        label = {"description": "Description"}[field]
        try:
            self.form_control(label, "TextInput")
        except ActionError:
            # Desk's web driver opens a collapsed section before editing its field.
            self.click_form_control(label, "Button")
        self.input(label, value, body=True)

    def control_shown(self, label):
        expected = {label}
        if label in {"Submit", "Cancel", "Amend"}:
            expected.add(label + " document")
        return any(element.get("accessibleLabel") in expected for element in self.tree())

    def click_control(self, label, scope=None):
        if scope == "connection":
            self.click_form_control(label, "Button")
            return
        if scope == "create_connection":
            self.click_form_control("Create " + label, "Button")
            return
        if label == "Close Error":
            if card := self.context.get("kanban_open_card"):
                self.find(re.escape(card), "Button", timeout=25)

            def error_control():
                return next((element for element in self.tree() if element.get("accessibleLabel") == label), None)

            close = error_control()
            if close:
                self.click(close)
                if not until(lambda: error_control() is None):
                    raise ActionError("The native Error dialog stayed open")
            return
        if label == "Close Email":
            self.click(self.find("Close", "Button"))
            return
        self.click_current(
            lambda: self.named_action(label, {"Button", "ListItem", "Tab", "Checkbox", "RadioButton"}),
            activate_roles={"Tab"},
        )

    def select_field(self, field, label, value):
        self.click_form_control(label, "ComboBox")
        if field != "valuation_method":
            raise ActionError(f"No keyboard sequence mapped for {field}")
        self.press("ArrowUp")
        self.press("Enter")
        actual = self.form_control(label, "ComboBox").get("accessibleValue")
        if actual != value:
            raise ActionError(f"{label} holds {actual!r}, expected {value!r}")

    def choose_link(self, field, label, target, query, choice):
        self.click_form_control(label, "TextInput")
        self.press("Control+a")
        self.key(query)
        if choice is not None:
            self.click_current(lambda: self.named_action(choice, {"ListItem"}))

    def grid_action(self, table, label, operation, row=1, field=None, value=None):
        if operation == "add":
            self.click_form_control(label + " Add Row", "Button")
        elif operation == "link" and (table, field, value) == ("taxes", "account_head", self.context.get("tax_account")):
            if route_parts(self.route()) != ["sales-order", self.context.get("order")]:
                raise ActionError("Account selection requires the disposable Sales Order")
            self.click_form_control(f"Edit Account Head row {row}", "Button")
            self.input("Search Account", value)
            self.click_current(lambda: self.named_action(value, {"ListItem"}))
        elif operation == "link":
            route = route_parts(self.route())
            if route not in (["delivery-note", "new"], ["delivery-note", "New Delivery Note"]) or (
                table, field, value
            ) != ("items", "item_code", self.context["document"]):
                raise ActionError("Item selection requires a disposable Delivery Note")
            self.named_action("Save document", {"Button"}, timeout=20, require_enabled=True)
            edit = f"Edit Item Code row {row}"
            if not any(element.get("accessibleRole") == "Button" for element in self.named_controls(edit)):
                self.click_form_control(label + " Add Row", "Button")
            self.click_form_control(edit, "Button")
            self.input("Search Item", value)
            self.click_current(lambda: self.named_action(value, {"ListItem"}))
        elif operation == "inline":
            field_label = {
                "conversion_factor": "Conversion Factor", "barcode": "Barcode", "qty": "Quantity",
                "rate": "Tax Rate" if table == "taxes" else "Rate",
            }[field]
            name = f"{field_label} row {row}"
            self.click_current(
                lambda: self.form_control("Edit " + name, "Button", require_enabled=True), activate_roles={"Button"},
            )
            self.input(name, value, body=True)
            self.press("Enter")
            # Transaction grids recalculate on commit. Wait for the edited
            # cell to return to an actionable state before the next step.
            self.named_action(f"Edit {label} row {row}", {"Button"}, require_enabled=True)
        else:
            self.click_form_control(f"Edit {label} row {row}", "Button")
            if operation == "move_up":
                self.click(self.find("Move Up", "Button"))
            elif operation == "delete":
                self.click(self.find("Delete Row", "Button"))
                if not self.control_shown("Done"):
                    return
            elif operation != "open":
                raise ActionError(f"Unknown grid operation {operation}")
            self.click(self.find("Done", "Button"))

    def form_number(self, field, label, table=None, row=1):
        name = f"{label} row {row}" if table else label
        pattern = None if table else re.compile(re.escape(name) + r"(?: \([A-Z]{3}\))?")
        control = self.form_control(name, "Text", needs_value=True, name_pattern=pattern)
        return numeric_value(control["accessibleValue"])

    def focus_field(self, field):
        print_fields = {"print_format": "Print Format", "pdf_page_size": "Paper Size", "print_font": "Font"}
        if field in print_fields:
            self.click_current(lambda: self.named_action(
                print_fields[field], {"ComboBox"}, timeout=25, require_enabled=True,
            ))
            self.press("Escape")
            return
        names = {field.casefold(), field_label(field).casefold()}
        roles = {"textinput", "combobox", "checkbox", "table"}

        def matches(element):
            return (element.get("accessibleRole") or "").casefold() in roles and (
                element.get("accessibleDescription") == field or label(element).casefold() in names
            )

        elements = self.tree()
        in_form = "FrappeFormView" in type_names(elements)
        if not in_form:
            control = until(lambda: next((element for element in self.tree() if matches(element)), None))
            if control:
                self.click(control)
                return
            raise ActionError(f"No accessible control for field {field!r}")

        header = self.find("Form header", "GroupBox")
        cursor = {"x": header["absolutePosition"]["x"] + 217, "y": self.viewport[1] // 2}
        field_top = header["absolutePosition"].get("y", 0) + header["size"]["height"] + 49
        tabs = [label(e) for e in elements if e.get("accessibleRole") == "Tab" and label(e)]
        for tab in [None, *tabs]:
            if tab is not None:
                self.click(self.find(re.escape(tab), "Tab"))
            for attempt in range(14):
                control = next((e for e in self.tree() if matches(e)), None)
                if control:
                    center = control["absolutePosition"]["y"] + control["size"]["height"] / 2
                    if field_top <= center <= self.viewport[1] - 20:
                        self.click(control)
                        return
                    delta = cursor["y"] - center
                else:
                    delta = 10000 if attempt == 0 else -420
                self.mcp.call("dispatch_pointer_scroll", windowHandle=self.window,
                              position=cursor, deltaX=0, deltaY=delta)
        raise ActionError(f"No visible native form control for field {field!r}")

    def set_filter(self, field, value):
        names = {field.casefold(), field_label(field).casefold()}
        control = until(lambda: next((element for element in self.tree()
                                      if element.get("accessibleRole") == "TextInput"
                                      and (element.get("accessibleDescription") == field
                                           or label(element).casefold() in names)), None))
        if control is None:
            raise ActionError(f"No native filter input for {field!r}")
        self.input(re.escape(label(control)), str(value))
        self.press("Enter")

    def add_filter(self, field, value):
        # Desk opens the popover and applies a standard filter by fieldname.
        self.click(self.find(r"Filter(?: \d+)?", "Button"))
        self.press("Escape")
        self.set_filter(field, value)

    def toggle_sort(self, field):
        self.click(self.find("|".join((re.escape(field), re.escape(field_label(field)))), timeout=2))

    def load_more(self):
        if "FrappeReportView" in type_names(self.tree()):
            self.click_current(lambda: self.named_action("Load More", {"Button"}))
            return
        self.click(self.find("Load More|Load more", "Button"))

    def set_page_size(self, size):
        tree = self.tree()
        if "FrappeReportView" in type_names(tree):
            self.click_current(lambda: self.named_action(f"{size} rows per page", {"Button"}))
            return
        page_size = next((
            element for element in tree
            if element.get("accessibleRole") == "RadioButton" and label(element) == str(size)
        ), None)
        if page_size is not None:
            self.click(page_size)
            return
        legacy_button = next((
            element for element in tree
            if element.get("accessibleRole") == "Button" and label(element) == f"{size} rows per page"
        ), None)
        if legacy_button is not None:
            self.click(legacy_button)
            return
        self.input("Page Size|Page size", str(size))
        self.press("Enter")

    def expand_grid_row(self, field, index):
        raise ActionError(f"Native grid expansion is not exposed for {field} row {index}")

    def toggle_tree_node(self, index):
        def node():
            rows = until(lambda: [element for element in self.tree()
                                  if element.get("accessibleRole") == "ListItem"
                                  and element.get("accessibleDescription") != "Tree root"]) or []
            if index >= len(rows):
                raise ActionError(f"Native tree has {len(rows)} accessible rows")
            return rows[index]

        self.click_current(node, activate_roles={"ListItem"})

    def move_kanban_card(self, card, column):
        if card != self.context.get("kanban_open_card"):
            raise ActionError("Kanban movement requires the disposable fixture card")
        # Each lane is its own vertical Flickable and the accessibility tree still lists clipped
        # cards. Dragging from a clipped card's coordinates never reaches its TouchArea even though
        # Slint MCP reports the drag as successful, so wheel the card's own (source) lane until the
        # card is really visible. Scrolling the destination lane cannot move the source card.
        for _ in range(12):
            source = self.find(re.escape(card), "Button")
            source_lane = self.kanban_lane_containing(source)
            lane_top = source_lane["absolutePosition"]["y"]
            lane_bottom = lane_top + source_lane["size"]["height"]
            card_center = source["absolutePosition"]["y"] + source["size"]["height"] / 2
            if lane_top + 36 <= card_center <= lane_bottom - 8:
                break
            delta = -min(360, card_center - lane_bottom + 96) if card_center >= lane_bottom else min(360, lane_top - card_center + 96)
            self.mcp.call("scroll_element", elementHandle=source_lane["handle"], deltaY=delta)
        else:
            raise ActionError(f"Kanban card {card} did not become visible in its lane")
        lane = self.find(re.escape(column), "GroupBox")
        origin, size = lane["absolutePosition"], lane["size"]
        source_x = source["absolutePosition"]["x"] + source["size"]["width"] / 2
        source_bottom = source["absolutePosition"]["y"] + source["size"]["height"]
        lane_x = origin["x"] + size["width"] / 2
        self.mcp.call("drag_element", elementHandle=source["handle"], target={
            "x": origin["x"] + (24 if source_x < lane_x else size["width"] - 24),
            "y": min(source_bottom + 24, origin["y"] + size["height"] - 24),
        })

        def moved():
            return any(
                label(element) == card
                and (element.get("accessibleRole") or "").casefold() == "button"
                and origin["x"] <= element["absolutePosition"]["x"] + element["size"]["width"] / 2
                <= origin["x"] + size["width"]
                for element in self.tree()
            )

        if not until(moved, timeout=15):
            raise ActionError(f"Kanban card {card} did not move to {column}")

    def kanban_lane_containing(self, element):
        center = element["absolutePosition"]["x"] + element["size"]["width"] / 2
        lanes = [lane for lane in self.tree()
                 if (lane.get("accessibleRole") or "").casefold() == "groupbox"
                 and lane["absolutePosition"]["x"] <= center <= lane["absolutePosition"]["x"] + lane["size"]["width"]]
        if not lanes:
            raise ActionError(f"No kanban lane contains {label(element)!r}")
        return min(lanes, key=lambda lane: lane["size"]["width"])

    def click_action(self, action_name):
        if action_name == "Delete comment":
            self.click_form_control("Comment actions", "Button")
            self.click_form_control("Delete comment", "Button")
            self.click(self.find("Yes", "Button"))
            return
        if action_name in {"Duplicate", "Delete", "Print", "Reload", "Email", "Copy to Clipboard"}:
            self.click_current(lambda: self.find("Document actions", "Button"), activate_roles={"Button"})
            self.click_current(lambda: self.find(re.escape(action_name), "Button"), activate_roles={"Button"})
            return
        if action_name in {"Submit", "Cancel", "Amend"}:
            order = self.context.get("order", "")
            if not order.startswith("e2e-") or self.route() != f"/app/sales-order/{order}":
                raise ActionError("Lifecycle actions require the disposable Sales Order")
            self.click_current(lambda: self.named_action(
                action_name + " document", {"Button"}, timeout=45, require_enabled=True,
            ))
            return
        labels = {
            "Save": "Save document", "Remove tag": f"Remove tag {self.context.get('tag', 'e2e-test')}",
            "Remove assignment": "Remove Administrator",
        }
        self.click_current(lambda: self.named_action(
            labels[action_name], {"Button"}, require_enabled=action_name == "Save",
        ))

    def add_tag(self, tag):
        self.click(self.find("Add Tags", "Button"))
        self.input("Tag", tag)
        self.press("Enter")

    def add_comment(self, text):
        self.input("Add comment", text, body=True)
        self.press("Enter")
        if not until(lambda: any(
            item.get("accessibleRole") == "TextInput" and not item.get("accessibleValue")
            for item in self.named_controls("Add comment")
        )):
            raise ActionError("The native comment draft did not clear after posting")

    def assign_to(self, user):
        self.click(self.find("Assign To", "Button"))
        self.input("Assign User", user)
        self.click(self.find("Add", "Button"))

    def back(self):
        self.click(self.find("Back", "Button"))

    def forward(self):
        self.click(self.find("Forward", "Button"))

    def route(self):
        tree = self.tree()
        heading = self.report_header(tree) or self.print_header(tree) or self.page_header(tree)
        if heading and heading.get("accessibleValue"):
            return unquote(heading["accessibleValue"])
        labels = {label(element) for element in tree}
        types = type_names(tree)
        crumbs = self.shell_breadcrumb(tree)
        if "Back to list" in labels:
            codes = [element.get("accessibleValue") for element in tree if label(element) == "Item Code"]
            code = next((code for code in codes if code), None)
            doctype_crumb = next((element for element in tree
                                  if "AppShell::doctype-breadcrumb" in element_types(element)), None)
            header = self.form_header(tree)
            name = header.get("accessibleValue") if header else None
            if doctype_crumb is not None:
                doctype, document = label(doctype_crumb), name or code or self.form_title(tree)
            elif (form_crumb := self.form_breadcrumb(tree)) is not None:
                doctype, document = form_crumb["accessibleValue"], name or code or self.form_title(tree)
            elif len(crumbs) >= 3:
                doctype, document = crumbs[-2], name or crumbs[-1]
            elif crumbs:
                doctype = crumbs[-1]
                document = name or code or self.form_title(tree)
            else:
                doctype, document = "Item", name or code or self.form_title(tree)
            document = document or code
            if document:
                return f"/app/{desk_slug(doctype)}/{document}"
            return f"{doctype} form (title not visible)"

        if (header := self.form_header(tree)) and (name := header.get("accessibleValue")):
            path = f"/app/{desk_slug(name)}"
            return f"{path}/{name}" if name == PAYMENT_RECONCILIATION else path

        if "FrappeReportView" in types:
            reports_index = next((index for index, crumb in enumerate(crumbs) if crumb == "Reports"), None)
            if reports_index is not None and len(crumbs) > reports_index + 1:
                return "/app/query-report/" + "/".join(crumbs[reports_index + 1:])
            if crumbs:
                return f"/app/{desk_slug(crumbs[-1])}/view/report"

        if "FrappeTreeView" in types:
            heading = self.tree_header(tree)
            if heading and heading.get("accessibleValue"):
                return heading["accessibleValue"]

        for type_name, view in (
            ("FrappeTreeView", "tree"), ("FrappeDashboardView", "dashboard"),
            ("FrappeKanbanView", "kanban"), ("FrappeCalendarView", "calendar"),
        ):
            if type_name in types and crumbs:
                subject = crumbs[-1]
                if view == "kanban":
                    # The shell breadcrumb displays the board name. The view's
                    # Add action names the DocType that owns the board.
                    subject = next(
                        (label(element).removeprefix("+ Add ") for element in tree
                         if element.get("accessibleRole") == "Button" and label(element).startswith("+ Add ")),
                        subject.removesuffix(" Kanban"),
                    )
                    if crumbs[-1] != subject + " Kanban":
                        return f"/app/{desk_slug(subject)}/view/kanban/{crumbs[-1]}"
                elif len(crumbs) >= 2 and subject.casefold() == view:
                    subject = crumbs[-2]
                elif view == "calendar":
                    subject = subject.removesuffix(" " + view.title())
                return f"/app/{desk_slug(subject)}/view/{view}"

        if "FrappePrintPreviewView" in types and len(crumbs) >= 3:
            return f"/app/print/{desk_slug(crumbs[-3])}/{crumbs[-2]}"

        if "FrappeListView" in types or "Reload List" in labels or "Refresh list" in labels:
            if crumbs:
                subject = crumbs[-1]
                return f"/app/{desk_slug(subject)}"
            if "Add Item" in labels or "+ Add Item" in labels:
                return "/app/item"

        if "FrappeWorkspaceView" in types:
            workspace = crumbs[-1] if crumbs else "Home"
            return "/app" if workspace == "Home" else "/app/" + desk_slug(workspace)
        return "unidentified native view"

    def title(self):
        tree = self.tree()
        if self.form_header(tree):
            return self.form_title(tree)
        heading = self.tree_header(tree) or self.report_header(tree) or self.print_header(tree) or self.page_header(tree)
        if heading:
            return label(heading)
        return " / ".join(self.shell_breadcrumb(tree))

    @staticmethod
    def tree_header(tree):
        return next((element for element in tree
                     if "FrappeTreeView::tree-heading" in element_types(element)), None)

    @staticmethod
    def page_header(tree):
        titles = {"FrappeListView::list-heading", "ViewPageHead::view-heading",
                  "FrappeWorkspaceView::workspace-heading"}
        return next((element for element in tree
                     if titles & element_types(element) and element.get("accessibleValue")), None)

    @staticmethod
    def report_header(tree):
        return next((element for element in tree
                     if "FrappeReportPanel::report-heading" in element_types(element)), None)

    @staticmethod
    def print_header(tree):
        return next((element for element in tree
                     if element.get("accessibleRole") == "Text"
                     and (element.get("accessibleValue") or "").startswith("/app/print/")), None)

    @staticmethod
    def form_header(tree):
        return next((element for element in tree
                     if "FrappeFormView::document-title" in element_types(element)), None)

    @staticmethod
    def form_breadcrumb(tree):
        return next((element for element in tree
                     if "FrappeFormView::doctype-breadcrumb" in element_types(element)
                     and element.get("accessibleValue")), None)

    @classmethod
    def form_title(cls, tree):
        header = cls.form_header(tree)
        return label(header) if header else ""

    @staticmethod
    def shell_breadcrumb(tree):
        identified = {
            part: label(element) for element in tree
            for part in element_types(element) & {"AppShell::doctype-breadcrumb", "AppShell::route-breadcrumb"}
        }
        if identified:
            return [crumb for part in ("AppShell::doctype-breadcrumb", "AppShell::route-breadcrumb")
                    for crumb in identified.get(part, "").split(" / ") if crumb]
        back = next((element for element in tree if label(element) == "Back"
                     and element.get("accessibleRole") == "Button"), None)
        if back is None:
            return []
        start_x = back["absolutePosition"]["x"] + 72
        parts = []
        for element in tree:
            position = element.get("absolutePosition", {})
            text = label(element).strip().removesuffix(" /")
            if (text and text != "/" and position.get("y", 0) == 0 and position.get("x", -1) >= start_x
                    and element.get("size", {}).get("height", 0) >= 40
                    and (element.get("accessibleRole") == "Text"
                         or "WorkspaceBreadcrumb" in element_types(element))):
                parts.append((position["x"], text))
        return [crumb for _, text in sorted(parts) for crumb in text.split(" / ")]

    def breadcrumb(self):
        tree = self.tree()
        if "FrappeListView" in type_names(tree) or any(label(element) in {"Reload List", "Refresh list"} for element in tree):
            # The list label in the shell is the page title. Desk has no
            # breadcrumb link on the list itself.
            return []
        crumb = self.form_breadcrumb(tree)
        if crumb:
            return [crumb["accessibleValue"]]
        return self.shell_breadcrumb(tree)

    def rpc_calls(self):
        return []

    def dom_snapshot(self):
        tree = self.tree()
        roles = [element.get("accessibleRole") for element in tree]
        types = type_names(tree)
        return {
            "buttons": roles.count("Button"),
            "dialogs": sum("Dialog" in name for name in types),
            "menu_items": roles.count("MenuItem"),
            "tree_nodes": sum("FrappeTreeNode" in name for name in types),
            "rows": sum(bool(list_row_document(element)) for element in tree),
            "grid_rows": sum("GridRow" in name for name in types),
        }

    def dialog_fields(self):
        return []

    def feedback(self, value):
        labels = {label(element).strip() for element in self.tree()}
        return value in labels

    def screenshot(self, path):
        result = self.mcp.call("take_screenshot", windowHandle=self.window, imageMimeType="image/png")
        image = next(entry for entry in result["content"] if entry["type"] == "image")
        path.write_bytes(base64.b64decode(image["data"]))

    def header(self, path):
        self.screenshot(path)
        header = self.find("Form header")
        point, size = header["absolutePosition"], header["size"]
        x, y = point.get("x", 0), point.get("y", 0)
        return x, y, x + size["width"], y + size["height"]

    def header_geometry(self):
        labels = {"Not Saved", "Previous document", "Next document"}
        bounds = {}
        for element in self.tree():
            name = label(element)
            if name in labels and name not in bounds:
                point, size = element["absolutePosition"], element["size"]
                bounds[name] = (point["x"], point["y"],
                                point["x"] + size["width"], point["y"] + size["height"])
        overlaps = []
        badge = bounds.get("Not Saved")
        if badge:
            left, top, right, bottom = badge
            for name in sorted(labels - {"Not Saved"}):
                if name in bounds:
                    x1, y1, x2, y2 = bounds[name]
                    area = max(0, min(right, x2) - max(left, x1)) * max(0, min(bottom, y2) - max(top, y1))
                    if area:
                        overlaps.append({"control": name, "area": area})
        return {"bounds": bounds, "notSavedOverlap": overlaps}
