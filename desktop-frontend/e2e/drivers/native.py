"""Drive the native Desk through the Slint MCP server in our child process."""

import base64
import ctypes
from ctypes import wintypes
import json
import os
import re
import socket
import subprocess
import time
from urllib.error import URLError
from urllib.parse import unquote, urlsplit
from urllib.request import Request, urlopen

from drivers import ActionError, SetupError, until


class Mcp:
    def __init__(self, port):
        self.url = f"http://127.0.0.1:{port}/mcp"
        self.sequence = 0
        self.session = None

    def rpc(self, method, params, notification=False):
        self.sequence += 1
        payload = {"jsonrpc": "2.0", "method": method, "params": params}
        if not notification:
            payload["id"] = self.sequence
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        tool = params.get("name") if method == "tools/call" else None
        timeout = 12 if tool in {"click_element", "dispatch_key_event"} else 3
        with urlopen(Request(self.url, json.dumps(payload).encode(), headers), timeout=timeout) as response:
            self.session = response.headers.get("Mcp-Session-Id", self.session)
            body = response.read().decode()
            if notification:
                return None
            if "text/event-stream" in response.headers.get("Content-Type", ""):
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


def element_types(element):
    return {
        part for entry in element.get("typeNamesAndIds", [])
        for part in ([entry] if isinstance(entry, str) else [entry.get("typeName"), entry.get("id")])
        if part
    }


class NativeDriver:
    def __init__(self, credentials, executable, context, viewport=(1366, 768)):
        self.credentials = credentials
        self.executable = executable
        self.context = context
        self.viewport = viewport
        self.process = None

    def close(self):
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            self.process.wait(timeout=8)
        self.process = None

    def open_route(self, route):
        path = unquote(urlsplit(route).path)
        doctype = "Item"
        if path in ("/app/item", "/app/customer"):
            screen, document = "5", ""
            if path == "/app/customer":
                doctype = "Customer"
        elif path == f"/app/customer/{self.context.get('customer')}":
            screen, document, doctype = "6", self.context["customer"], "Customer"
        elif path == f"/app/sales-order/{self.context.get('order')}":
            screen, document, doctype = "6", self.context["order"], "Sales Order"
        elif path.startswith("/app/item/"):
            screen, document = "6", path.rsplit("/", 1)[1]
            if document != self.context["document"]:
                raise ActionError("Native form launch requires the disposable Item")
        elif path == "/app":
            screen, document = "9", ""
        else:
            raise ActionError(f"No startup screen mapped to {path}")
        for attempt in range(3):
            try:
                self.launch(screen, document, doctype)
                if not until(self.desk_ready, timeout=25):
                    raise SetupError("Native Desk did not become visible after sign-in")
                return
            except SetupError as error:
                if str(error) != "Native Desk sign-in returned HTTP 429" or attempt == 2:
                    raise
                self.close()
                time.sleep(2 * (attempt + 1))
            except Exception as error:
                raise SetupError(f"Native launch failed: {error}") from error

    def launch(self, screen, document, doctype="Item"):
        self.close()
        if not self.executable.is_file():
            raise SetupError(f"Native executable not found: {self.executable}")
        with socket.socket() as reserved:
            reserved.bind(("127.0.0.1", 0))
            port = reserved.getsockname()[1]
        env = {
            **os.environ, "KHITMEE_ERP_URL": self.credentials.url,
            "KHITMEE_ERP_USER": self.credentials.user, "KHITMEE_ERP_PASS": self.credentials.password,
            "KHITMEE_INITIAL_SCREEN": screen, "KHITMEE_FRAPPE_DOCTYPE": doctype,
            "KHITMEE_FRAPPE_DOCUMENT": document, "SLINT_MCP_PORT": str(port),
            "SLINT_EMIT_DEBUG_INFO": "1", "SLINT_SCALE_FACTOR": "1",
        }
        self.process = subprocess.Popen(
            [str(self.executable)], env=env, cwd=self.executable.parent,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        self.mcp = Mcp(port)

        def connect():
            if self.process.poll() is not None:
                raise ActionError(f"Native process exited with code {self.process.returncode}")
            try:
                return self.mcp.initialize()
            except (URLError, TimeoutError):
                return False

        if not until(connect, timeout=15):
            raise ActionError("Native Slint MCP did not initialize")
        windows = until(lambda: self.mcp.data("list_windows")["windowHandles"], timeout=12)
        if not windows:
            raise ActionError("Native app did not expose a window via Slint MCP")
        self.window = windows[0]
        self.resize()

    def desk_ready(self):
        tree = self.tree()
        buttons = {label(element) for element in tree if element.get("accessibleRole") == "Button"}
        if "Back" in buttons:
            return True
        if "Login" in buttons:
            for element in tree:
                failure = re.match(r"HTTP (\d{3})\b", label(element))
                if failure:
                    raise SetupError(f"Native Desk sign-in returned HTTP {failure[1]}")
        return False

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
        properties = self.window_properties()
        return self.mcp.data(
            "get_element_tree", elementHandle=properties["rootElementHandle"], maxElements=3000,
        )["elements"]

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

    def click_sidebar(self, label):
        self.click(self.find(re.escape(label), "Button"))

    def click_breadcrumb(self, index):
        breadcrumb = self.breadcrumb()
        self.click(next(element for element in self.tree()
                        if "WorkspaceBreadcrumb" in element_types(element)
                        and label(element) == breadcrumb[index]))

    def open_list_row(self, index, name=None):
        if name is None:
            rows = until(lambda: [element for element in self.tree()
                                  if element.get("accessibleRole") == "ListItem"])
            if index >= len(rows):
                raise ActionError(f"Item list has {len(rows)} accessible rows")
            name = label(rows[index])
        if name != self.context["document"]:
            raise ActionError("List interaction requires the disposable Item")
        self.click(self.find(re.escape(name), "ListItem"))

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

    def form_control(self, pattern, role):
        back = self.find("Back to list", "Button")
        cursor = {"x": back["absolutePosition"]["x"] + 200, "y": self.viewport[1] // 2}
        for attempt in range(14):
            try:
                element = self.find(pattern, role, timeout=0)
            except ActionError:
                delta = 10000 if attempt == 0 else -420
            else:
                center = element["absolutePosition"]["y"] + element["size"]["height"] / 2
                if 145 <= center <= self.viewport[1] - 20:
                    return element
                delta = cursor["y"] - center
            self.mcp.call("dispatch_pointer_scroll", windowHandle=self.window,
                          position=cursor, deltaX=0, deltaY=delta)
        raise ActionError(f"No visible native form {role} matching {pattern!r} after scrolling")

    def input(self, pattern, value, *, body=False):
        element = self.form_control(pattern, "TextInput") if body else self.find(pattern, "TextInput")
        self.click(element)
        # The accessibility value setter does not run custom Slint field edited
        # callbacks on wrapper rectangles. Send the same keys as a Desk user.
        self.press("Control+a")
        self.key(value if value else KEYS["Backspace"])
        actual = self.find(pattern, "TextInput").get("accessibleValue")
        if actual != value:
            raise ActionError(f"Native input {pattern!r} holds {actual!r}, expected {value!r}")

    def set_field(self, field, value):
        self.input(re.escape({"description": "Description"}[field]), value, body=True)

    def control_shown(self, label):
        expected = {label}
        if label in {"Submit", "Cancel", "Amend"}:
            expected.add(label + " document")
        return any(element.get("accessibleLabel") in expected for element in self.tree())

    def click_control(self, label, scope=None):
        if scope == "connection":
            self.click(self.form_control(re.escape(label), "Button"))
            return
        if label == "Close Email":
            self.click(self.find("Close", "Button"))
            return
        self.click(self.find(re.escape(label)))

    def select_field(self, field, label, value):
        pattern = re.escape(label)
        self.click(self.form_control(pattern, "ComboBox"))
        if field != "valuation_method":
            raise ActionError(f"No keyboard sequence mapped for {field}")
        self.press("ArrowUp")
        self.press("Enter")
        actual = self.find(pattern, "ComboBox").get("accessibleValue")
        if actual != value:
            raise ActionError(f"{label} holds {actual!r}, expected {value!r}")

    def choose_link(self, field, label, target, query, choice):
        control = self.form_control(re.escape(label), "TextInput")
        self.click(control)
        self.press("Control+a")
        self.key(query)
        if choice is not None:
            self.click(self.find(re.escape(choice), "ListItem"))

    def grid_action(self, table, label, operation, row=1, field=None, value=None):
        if operation == "add":
            self.click(self.form_control(re.escape(label) + " Add Row", "Button"))
        elif operation == "inline":
            field_label = {"conversion_factor": "Conversion Factor", "barcode": "Barcode", "qty": "Quantity"}[field]
            name = re.escape(f"{field_label} row {row}")
            self.click(self.form_control("Edit " + name, "Button"))
            self.input(name, value, body=True)
            self.press("Enter")
        else:
            self.click(self.form_control(re.escape(f"Edit {label} row {row}"), "Button"))
            if operation == "move_up":
                self.click(self.find("Move Up", "Button"))
            elif operation == "delete":
                self.click(self.find("Delete Row", "Button"))
                if not self.control_shown("Done"):
                    return
            elif operation != "open":
                raise ActionError(f"Unknown grid operation {operation}")
            self.click(self.find("Done", "Button"))

    def click_action(self, action_name):
        if action_name == "Delete comment":
            self.click(self.form_control("Comment actions", "Button"))
            self.click(self.find("Delete comment", "Button"))
            self.click(self.find("Yes", "Button"))
            return
        if action_name in {"Duplicate", "Delete", "Print", "Reload", "Email", "Copy to Clipboard"}:
            if action_name == "Print":
                self.click(self.find("Print document", "Button"))
                return
            if action_name == "Duplicate" and self.control_shown("Duplicate"):
                self.click(self.find("Duplicate", "Button"))
                return
            self.click(self.find("Document actions", "Button"))
            self.click(self.find(re.escape(action_name)))
            return
        if action_name in {"Submit", "Cancel", "Amend"}:
            order = self.context.get("order", "")
            if not order.startswith("e2e-") or self.route() != f"/app/sales-order/{order}":
                raise ActionError("Lifecycle actions require the disposable Sales Order")
            self.click(self.find(action_name + " document", "Button"))
            return
        labels = {
            "Save": "Save document", "Remove tag": "Remove tag e2e-test",
            "Remove assignment": "Remove Administrator",
        }
        self.click(self.find(labels[action_name], "Button"))

    def add_tag(self, tag):
        self.click(self.find("Add Tags", "Button"))
        self.input("Tag", tag)
        self.press("Enter")

    def add_comment(self, text):
        self.input("Add comment", text, body=True)
        self.press("Enter")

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
        labels = {label(element) for element in tree}
        if "Back to list" in labels:
            crumbs = self.shell_breadcrumb(tree)
            if self.context.get("customer") and "Customer" in crumbs:
                return f"/app/customer/{crumbs[-1]}"
            if self.context.get("order") and "Sales Order" in crumbs:
                return f"/app/sales-order/{crumbs[-1]}"
            codes = [element.get("accessibleValue") for element in tree if label(element) == "Item Code"]
            code = next((code for code in codes if code), None)
            if not code:
                crumbs = self.shell_breadcrumb(tree)
                code = crumbs[-1] if len(crumbs) >= 2 and crumbs[-2] == "Item" else self.form_title(tree)
            return f"/app/item/{code}" if code else "Item form (title not visible)"
        if "Refresh list" in labels and ("Add Item" in labels or "+ Add Item" in labels):
            return "/app/item"
        if "Refresh list" in labels:
            crumbs = self.shell_breadcrumb(tree)
            if crumbs:
                return "/app/" + crumbs[-1].lower().replace(" ", "-")
        if any("FrappeWorkspaceView" in element_types(element) for element in tree):
            crumbs = self.shell_breadcrumb(tree)
            workspace = crumbs[-1] if crumbs else "Home"
            return "/app" if workspace == "Home" else "/app/" + workspace.lower().replace(" ", "-")
        return "unidentified native view"

    def title(self):
        tree = self.tree()
        if any(label(element) == "Back to list" for element in tree):
            return self.form_title(tree)
        return " / ".join(self.shell_breadcrumb(tree))

    @staticmethod
    def form_title(tree):
        header = next((element for element in tree
                       if "FrappeFormView::document-title" in element_types(element)), None)
        return label(header) if header else ""

    @staticmethod
    def shell_breadcrumb(tree):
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
        return self.shell_breadcrumb(self.tree())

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
        return (point["x"], point["y"], point["x"] + size["width"], point["y"] + size["height"])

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
