"""Own a dedicated Edge process tree and preserve CPU accounting across child exits."""

import ctypes
import os
from pathlib import Path
import subprocess
from ctypes import wintypes
from uuid import uuid4

import _winapi

from measure import process_snapshot


kernel = ctypes.WinDLL("kernel32", use_last_error=True)


def winapi(name, result, *arguments):
    function = getattr(kernel, name)
    function.restype = result
    function.argtypes = arguments
    return function


create_job = winapi("CreateJobObjectW", wintypes.HANDLE, ctypes.c_void_p, wintypes.LPCWSTR)
open_job = winapi("OpenJobObjectW", wintypes.HANDLE, wintypes.DWORD, wintypes.BOOL, wintypes.LPCWSTR)
assign_job = winapi("AssignProcessToJobObject", wintypes.BOOL, wintypes.HANDLE, wintypes.HANDLE)
terminate_job = winapi("TerminateJobObject", wintypes.BOOL, wintypes.HANDLE, wintypes.UINT)
resume_thread = winapi("ResumeThread", wintypes.DWORD, wintypes.HANDLE)
query_job = winapi("QueryInformationJobObject", wintypes.BOOL, wintypes.HANDLE, ctypes.c_int,
                   ctypes.c_void_p, wintypes.DWORD, ctypes.c_void_p)


class Accounting(ctypes.Structure):
    _fields_ = [
        ("user_time", ctypes.c_int64), ("kernel_time", ctypes.c_int64),
        ("period_user_time", ctypes.c_int64), ("period_kernel_time", ctypes.c_int64),
        ("page_faults", wintypes.DWORD), ("total_processes", wintypes.DWORD),
        ("active_processes", wintypes.DWORD), ("terminated_processes", wintypes.DWORD),
    ]


class EdgeJob:
    def __init__(self, profile, port):
        self.name = f"Local\\KhitmeeEdgePerf-{uuid4().hex}"
        self.profile = profile
        self.port = port

    def __enter__(self):
        override = os.environ.get("KHITMEE_PERF_EDGE_EXE")
        candidates = [Path(override)] if override else [
            Path(os.environ[key]) / "Microsoft/Edge/Application/msedge.exe"
            for key in ("ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA") if key in os.environ
        ]
        executable = next((path for path in candidates if path.is_file()), None)
        if executable is None:
            raise RuntimeError("Microsoft Edge executable was not found")
        command = [
            str(executable), f"--user-data-dir={self.profile}",
            f"--remote-debugging-port={self.port}", "--remote-debugging-address=127.0.0.1",
            "--headless=new", "--no-first-run", "--no-default-browser-check",
            "--disable-background-networking", "about:blank",
        ]
        self.handle = create_job(None, self.name)
        if not self.handle:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            process, thread, _, _ = _winapi.CreateProcess(
                str(executable), subprocess.list2cmdline(command), None, None, False,
                0x00000004 | subprocess.CREATE_NO_WINDOW, None, None, subprocess.STARTUPINFO(),
            )
            try:
                if not assign_job(self.handle, process) or resume_thread(thread) == 0xFFFFFFFF:
                    error = ctypes.get_last_error()
                    _winapi.TerminateProcess(process, 1)
                    raise ctypes.WinError(error)
            finally:
                _winapi.CloseHandle(thread)
                _winapi.CloseHandle(process)
        except BaseException:
            self.__exit__()
            raise
        return self

    def __exit__(self, *_):
        try:
            terminate_job(self.handle, 0)
        finally:
            _winapi.CloseHandle(self.handle)


def job_snapshot(name):
    handle = open_job(0x0004, False, name)  # JOB_OBJECT_QUERY
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        accounting = Accounting()
        if not query_job(handle, 1, ctypes.byref(accounting), ctypes.sizeof(accounting), None):
            raise ctypes.WinError(ctypes.get_last_error())

        # JobObjectBasicProcessIdList is a fixed header followed by ULONG_PTR PIDs.
        size = max(32, accounting.active_processes * 2)
        while True:
            pids = (ctypes.c_size_t * size)()
            if query_job(handle, 3, pids, ctypes.sizeof(pids), None):
                break
            if ctypes.get_last_error() != 234 or size >= 4096:  # ERROR_MORE_DATA
                raise ctypes.WinError(ctypes.get_last_error())
            size *= 2
        header = ctypes.cast(pids, ctypes.POINTER(wintypes.DWORD))
        offset = 2 * ctypes.sizeof(wintypes.DWORD) // ctypes.sizeof(ctypes.c_size_t)
        snapshots = [
            sample for pid in pids[offset:offset + header[1]]
            if (sample := process_snapshot(pid)) is not None
        ]
        if not snapshots:
            raise RuntimeError("the Edge job has no live processes")
        return {
            "cpu_seconds": (accounting.user_time + accounting.kernel_time) / 10_000_000,
            "private_bytes": sum(sample["private_bytes"] for sample in snapshots),
        }
    finally:
        _winapi.CloseHandle(handle)
