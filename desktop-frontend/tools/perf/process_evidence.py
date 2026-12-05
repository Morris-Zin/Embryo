"""Read Windows process counters or interact with an owned probe window."""

import argparse
import ctypes
import json
import time
from ctypes import wintypes

from measure import process_snapshot, process_tree


def snapshot(pids):
    counters = {pid: process_snapshot(pid) for pid in pids}
    if not counters or any(value is None for value in counters.values()):
        raise RuntimeError("a measured process could not be sampled")
    return {"time": time.perf_counter(), "processes": counters}


def owned_window(pid):
    user32 = ctypes.windll.user32
    callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    user32.GetWindowThreadProcessId.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.DWORD))
    user32.IsWindowVisible.argtypes = (wintypes.HWND,)
    user32.GetClientRect.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.RECT))
    windows = []

    @callback_type
    def add_window(hwnd, _):
        window_pid = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(window_pid))
        if window_pid.value == pid and user32.IsWindowVisible(hwnd):
            client = wintypes.RECT()
            if user32.GetClientRect(hwnd, ctypes.byref(client)) and client.right >= 1024 and client.bottom >= 680:
                windows.append(hwnd)
        return True

    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    user32.EnumWindows(add_window, 0)
    if len(windows) != 1:
        raise RuntimeError(f"expected one visible window for probe process, found {len(windows)}")
    return windows[0]


def resize_client(pid, width, height):
    hwnd = owned_window(pid)
    user32 = ctypes.windll.user32
    user32.GetWindowRect.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.RECT))
    user32.SetWindowPos.argtypes = (wintypes.HWND, wintypes.HWND, ctypes.c_int, ctypes.c_int,
                                  ctypes.c_int, ctypes.c_int, wintypes.UINT)
    client = wintypes.RECT()
    outer = wintypes.RECT()
    if not (user32.GetClientRect(hwnd, ctypes.byref(client)) and user32.GetWindowRect(hwnd, ctypes.byref(outer))):
        raise RuntimeError("could not read Windows client geometry")
    if not user32.SetWindowPos(
        hwnd, None, 0, 0,
        width + (outer.right - outer.left) - client.right,
        height + (outer.bottom - outer.top) - client.bottom,
        0x0016,  # SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE
    ):
        raise RuntimeError("could not resize Windows client")


def type_key(pid, key):
    if len(key) != 1 or key not in "abcdefghijklmnopqrstuvwxyz0123456789":
        raise ValueError("expected one lowercase ASCII letter or digit")
    hwnd = owned_window(pid)
    user32 = ctypes.windll.user32
    user32.MapVirtualKeyW.argtypes = (wintypes.UINT, wintypes.UINT)
    user32.PostMessageW.argtypes = (wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM)
    virtual_key = ord(key.upper())
    scan_code = user32.MapVirtualKeyW(virtual_key, 0)
    key_info = 1 | (scan_code << 16)
    # Deliver a normal key to the owned window's message queue without changing
    # system focus. Winit translates WM_KEYDOWN into the text event.
    if not user32.PostMessageW(hwnd, 0x0100, virtual_key, key_info):
        raise RuntimeError("could not post probe key press")


def click_client(pid, x, y):
    hwnd = owned_window(pid)
    user32 = ctypes.windll.user32
    user32.PostMessageW.argtypes = (wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM)
    client = wintypes.RECT()
    if not user32.GetClientRect(hwnd, ctypes.byref(client)) or not (0 <= x < client.right and 0 <= y < client.bottom):
        raise ValueError("probe click must be within the measured window")
    position = x | (y << 16)
    # Send the normal Windows pointer sequence without moving the system cursor.
    for message, buttons in ((0x0200, 0), (0x0201, 1), (0x0202, 0)):
        if not user32.PostMessageW(hwnd, message, buttons, position):
            raise RuntimeError("could not post probe mouse click")


def main():
    parser = argparse.ArgumentParser()
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--tree", type=int)
    action.add_argument("--pids", type=int, nargs="+")
    action.add_argument("--job", help="Sample the dedicated Edge job by name")
    action.add_argument("--resize", type=int, nargs=3, metavar=("PID", "WIDTH", "HEIGHT"))
    action.add_argument("--key", nargs=2, metavar=("PID", "KEY"))
    action.add_argument("--click", type=int, nargs=3, metavar=("PID", "X", "Y"))
    args = parser.parse_args()
    if args.resize:
        resize_client(*args.resize)
    elif args.key:
        type_key(int(args.key[0]), args.key[1])
    elif args.click:
        click_client(*args.click)
    elif args.job:
        from edge_job import job_snapshot

        print(json.dumps({"time": time.perf_counter(), "processes": {"edge-job": job_snapshot(args.job)}}))
    else:
        print(json.dumps(snapshot(process_tree(args.tree) if args.tree else args.pids)))


if __name__ == "__main__":
    main()
