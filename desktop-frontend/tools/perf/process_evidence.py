"""Read Windows process counters or resize the client of an owned probe window."""

import argparse
import ctypes
import json
import time
from ctypes import wintypes

from measure import process_snapshot, process_tree


class MemoryRegion(ctypes.Structure):
    _fields_ = [
        ("base", ctypes.c_void_p),
        ("allocation", ctypes.c_void_p),
        ("allocation_protect", wintypes.DWORD),
        ("partition", wintypes.WORD),
        ("size", ctypes.c_size_t),
        ("state", wintypes.DWORD),
        ("protect", wintypes.DWORD),
        ("kind", wintypes.DWORD),
    ]


def committed_allocations(pid):
    from measure import kernel32, PROCESS_QUERY_INFORMATION

    query = kernel32.VirtualQueryEx
    query.argtypes = [wintypes.HANDLE, ctypes.c_void_p, ctypes.POINTER(MemoryRegion), ctypes.c_size_t]
    query.restype = ctypes.c_size_t
    handle = kernel32.OpenProcess(PROCESS_QUERY_INFORMATION, False, pid)
    if not handle:
        raise RuntimeError("could not open the measured process")
    allocations = {}
    try:
        region = MemoryRegion()
        address = 0
        while query(handle, address, ctypes.byref(region), ctypes.sizeof(region)):
            if region.state == 0x1000:  # MEM_COMMIT
                key = f"{region.kind:x}:{region.allocation:x}"
                allocations[key] = allocations.get(key, 0) + region.size
            address = (region.base or 0) + region.size
        return allocations
    finally:
        kernel32.CloseHandle(handle)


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


def main():
    parser = argparse.ArgumentParser()
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--tree", type=int)
    action.add_argument("--pids", type=int, nargs="+")
    action.add_argument("--job", help="Sample the dedicated Edge job by name")
    action.add_argument("--resize", type=int, nargs=3, metavar=("PID", "WIDTH", "HEIGHT"))
    action.add_argument("--key", nargs=2, metavar=("PID", "KEY"))
    action.add_argument("--committed-allocations", type=int, metavar="PID")
    args = parser.parse_args()
    if args.resize:
        resize_client(*args.resize)
    elif args.key:
        type_key(int(args.key[0]), args.key[1])
    elif args.committed_allocations:
        print(json.dumps(committed_allocations(args.committed_allocations)))
    elif args.job:
        from edge_job import job_snapshot

        print(json.dumps({"time": time.perf_counter(), "processes": {"edge-job": job_snapshot(args.job)}}))
    else:
        print(json.dumps(snapshot(process_tree(args.tree) if args.tree else args.pids)))


if __name__ == "__main__":
    main()
