"""Run the base replay with a Windows logon boundary at the candidate launch."""

import ctypes
from ctypes import wintypes as win
import hashlib
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
from types import SimpleNamespace
from uuid import uuid4


def tree_digest(root):
    if not root.is_dir():
        raise RuntimeError("The base replay worktree is missing.")

    def unreadable(error):
        raise error

    digest = hashlib.sha256()
    for directory, dirs, files in os.walk(root, onerror=unreadable):
        dirs.sort()
        for name in sorted(dirs + files):
            path = Path(directory) / name
            info = path.lstat()
            if (getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
                    or stat.S_ISLNK(info.st_mode)):
                raise RuntimeError(f"Unexpected link in the base replay worktree: {path}")
            digest.update(b"D" if stat.S_ISDIR(info.st_mode) else b"F")
            digest.update(path.relative_to(root).as_posix().encode() + b"\0")
            if stat.S_ISREG(info.st_mode):
                with path.open("rb") as stream:
                    digest.update(hashlib.file_digest(stream, "sha256").digest())
            elif not stat.S_ISDIR(info.st_mode):
                raise RuntimeError(f"Unexpected file type in the base replay worktree: {path}")
    return digest.digest()


def run_checked(root, replay):
    before = tree_digest(root)
    try:
        return replay()
    finally:
        if tree_digest(root) != before:
            raise RuntimeError("The base replay worktree changed during candidate execution.")


class StartupInfo(ctypes.Structure):
    _fields_ = [("size", win.DWORD)] + [(name, win.LPWSTR) for name in ("reserved", "desktop", "title")] + [
        (name, win.DWORD) for name in ("x", "y", "width", "height", "chars_x", "chars_y", "fill", "flags")
    ] + [("show", win.WORD), ("reserved_size", win.WORD), ("reserved_bytes", ctypes.c_void_p)] + [
        (name, win.HANDLE) for name in ("stdin", "stdout", "stderr")
    ]


class ProcessInformation(ctypes.Structure):
    _fields_ = [("process", win.HANDLE), ("thread", win.HANDLE), ("pid", win.DWORD), ("tid", win.DWORD)]


class JobLimits(ctypes.Structure):
    _fields_ = [
        ("process_time", ctypes.c_int64), ("job_time", ctypes.c_int64), ("flags", win.DWORD),
        ("working_set_min", ctypes.c_size_t), ("working_set_max", ctypes.c_size_t),
        ("active_processes", win.DWORD), ("affinity", ctypes.c_size_t), ("priority", win.DWORD),
        ("scheduling", win.DWORD),
    ]


class ExtendedJobLimits(ctypes.Structure):
    _fields_ = [("basic", JobLimits), ("io_counters", ctypes.c_uint64 * 6),
                ("memory_limits_and_peaks", ctypes.c_size_t * 4)]


def windows_function(library, name, result, *args):
    function = getattr(ctypes.WinDLL(library, use_last_error=True), name)
    function.argtypes = args
    function.restype = result
    return function


class IsolatedProcess:
    def __init__(self, argv, env, cwd, account, password):
        import _winapi

        create = windows_function("advapi32", "CreateProcessWithLogonW", win.BOOL,
                                  win.LPCWSTR, win.LPCWSTR, win.LPCWSTR, win.DWORD,
                                  win.LPCWSTR, win.LPWSTR, win.DWORD, ctypes.c_void_p, win.LPCWSTR,
                                  ctypes.POINTER(StartupInfo), ctypes.POINTER(ProcessInformation))
        create_job = windows_function("kernel32", "CreateJobObjectW", win.HANDLE, ctypes.c_void_p, win.LPCWSTR)
        set_limits = windows_function("kernel32", "SetInformationJobObject", win.BOOL,
                                      win.HANDLE, ctypes.c_int, ctypes.c_void_p, win.DWORD)
        assign = windows_function("kernel32", "AssignProcessToJobObject", win.BOOL, win.HANDLE, win.HANDLE)
        resume = windows_function("kernel32", "ResumeThread", win.DWORD, win.HANDLE)

        self.api = _winapi
        self.returncode = None
        self.job = create_job(None, None)
        if not self.job:
            raise ctypes.WinError(ctypes.get_last_error())
        limits = ExtendedJobLimits()
        limits.basic.flags = 0x2000 | 0x0008  # Kill on close, enforce active process limit.
        limits.basic.active_processes = 1
        startup = StartupInfo(size=ctypes.sizeof(StartupInfo))
        process = ProcessInformation()
        command = ctypes.create_unicode_buffer(subprocess.list2cmdline(argv))
        environment = ctypes.create_unicode_buffer("\0".join(f"{key}={env[key]}" for key in sorted(env)) + "\0")
        try:
            if not set_limits(self.job, 9, ctypes.byref(limits), ctypes.sizeof(limits)):
                raise ctypes.WinError(ctypes.get_last_error())
            # No caller handles, profile, or environment are passed to the child. It starts suspended
            # so it cannot create subprocesses or outlive replay before assignment to the job.
            flags = 0x00000004 | 0x00000400 | 0x08000000  # Suspended, Unicode environment, no console.
            if not create(account, ".", password, 0, argv[0], command, flags, environment, str(cwd),
                          ctypes.byref(startup), ctypes.byref(process)):
                raise ctypes.WinError(ctypes.get_last_error())
            if not assign(self.job, process.process) or resume(process.thread) == 0xFFFFFFFF:
                raise ctypes.WinError(ctypes.get_last_error())
        except BaseException:
            if process.process:
                try:
                    _winapi.TerminateProcess(process.process, 1)
                finally:
                    _winapi.CloseHandle(process.process)
            _winapi.CloseHandle(self.job)
            raise
        finally:
            if process.thread:
                _winapi.CloseHandle(process.thread)
        self.handle = process.process

    def poll(self):
        if self.returncode is None and self.api.WaitForSingleObject(self.handle, 0) == 0:
            self.returncode = self.api.GetExitCodeProcess(self.handle)
            self.api.CloseHandle(self.handle)
            self.api.CloseHandle(self.job)
        return self.returncode

    def wait(self, timeout):
        if self.returncode is None and self.api.WaitForSingleObject(self.handle, int(timeout * 1000)) != 0:
            raise subprocess.TimeoutExpired("isolated replay process", timeout)
        return self.poll()

    def terminate(self):
        if self.poll() is None:
            self.api.TerminateProcess(self.handle, 1)

    kill = terminate


class Launcher:
    # The base headless driver owns the values of these settings, including the synthetic login.
    replay_environment = {
        "SLINT_BACKEND", "SLINT_MCP_PORT", "SLINT_EMIT_DEBUG_INFO", "SLINT_SCALE_FACTOR",
        "KHITMEE_ALLOW_MULTIPLE_INSTANCES", "KHITMEE_ERP_URL", "KHITMEE_ERP_USER", "KHITMEE_ERP_PASS",
        "KHITMEE_TAPE_CALENDAR_CLOCK", "KHITMEE_TAPE_TRANSACTION_CLOCK", "KHITMEE_INITIAL_SCREEN",
        "KHITMEE_FRAPPE_DOCTYPE", "KHITMEE_FRAPPE_DOCUMENT", "KHITMEE_REPORT_NAME", "NO_PROXY",
    }

    def __init__(self, root, account, sid, password, executable):
        self.root = root
        self.account = account
        self.sid = sid
        self.password = password
        self.executable = executable
        self.system_root = Path(os.environ["SystemRoot"])
        self.openssl_bin = Path(os.environ["ProgramFiles"]) / "OpenSSL/bin"
        self.launched = 0
        self.failed = False

    def start(self, argv, env, seed=None):
        scratch = self.root / uuid4().hex
        scratch.mkdir()
        for directory in ("Roaming", "Local", "Temp"):
            (scratch / directory).mkdir()
        if seed is not None:
            shutil.copyfile(seed, scratch / "desktop-state.json")
        env.update({
            "APPDATA": str(scratch / "Roaming"), "LOCALAPPDATA": str(scratch / "Local"),
            "TEMP": str(scratch / "Temp"), "TMP": str(scratch / "Temp"), "KHITMEE_STATE_DIR": str(scratch),
            "USERPROFILE": str(scratch), "HOMEDRIVE": scratch.drive, "HOMEPATH": str(scratch)[len(scratch.drive):],
            "SystemRoot": str(self.system_root),
            "PATH": os.pathsep.join(map(str, (self.system_root / "System32", self.openssl_bin))),
        })
        subprocess.run([str(self.system_root / "System32/icacls.exe"), str(scratch),
                        "/grant:r", f"*{self.sid}:(OI)(CI)(M)"], check=True, stdout=subprocess.DEVNULL)
        return IsolatedProcess(argv, env, scratch, self.account, self.password)

    def popen(self, argv, *, env, cwd, stdout, stderr):
        try:
            if Path(argv[0]) != self.executable or len(argv) != 2:
                raise RuntimeError("Unexpected launch from the base headless driver.")
            child_env = {key: env[key] for key in self.replay_environment if key in env}
            process = self.start(argv, child_env, Path(cwd) / "desktop-state.json")
        except Exception:
            self.failed = True
            raise
        self.launched += 1
        return process

    def verify_permissions(self, protected):
        # Use the same logon API and job as the candidate, with a trusted executable and a fresh scratch directory.
        protected = [Path(path).resolve() for path in protected]
        if not protected:
            raise RuntimeError("The replay isolation permission probe has no protected paths.")
        for path in protected:
            if not path.is_file():
                raise RuntimeError(f"The replay isolation permission probe target is not a file: {path}")
        probe_environment = {f"TAPE_PROTECTED_{index}": str(path) for index, path in enumerate(protected)}
        checks = []
        for index in range(len(protected)):
            checks.extend((
                f"if not defined TAPE_PROTECTED_{index} exit /b 1",
                f'>>"%TAPE_PROTECTED_{index}%" type nul && exit /b 1',
            ))
        script = "\r\n".join((
            "@echo off",
            "if not defined KHITMEE_STATE_DIR exit /b 1",
            '>"%KHITMEE_STATE_DIR%\\probe.txt" echo probe || exit /b 1',
            *checks,
            "exit /b 0",
            "",
        ))
        probe_script = self.root / "verify-permissions.cmd"
        probe_script.write_bytes(script.encode("ascii"))
        cmd = self.system_root / "System32/cmd.exe"
        probe = self.start([str(cmd), "/d", "/e:on", "/v:off", "/c", str(probe_script)], probe_environment)
        try:
            if probe.wait(timeout=30) != 0:
                raise RuntimeError("The replay isolation permission probe failed.")
        finally:
            if probe.poll() is None:
                probe.terminate()
                probe.wait(timeout=5)
        print("Isolated account can write scratch. Workspace, base tooling, evidence, and executable are write-protected.",
              flush=True)


def main():
    worktree, tools, executable, out = (Path(value).resolve() for value in sys.argv[1:5])
    launcher = Launcher(executable.parent, os.environ["TAPE_ISOLATION_ACCOUNT"],
                        os.environ["TAPE_ISOLATION_SID"], os.environ.pop("TAPE_ISOLATION_PASSWORD"), executable)

    def replay_base_driver():
        # The trusted PR base can predate the launcher. Override only its headless launch, keeping
        # scenario selection, traffic, assertions and evidence production in the exact base tooling.
        sys.path.insert(0, str(tools))
        import replay

        launcher.verify_permissions([Path.cwd() / "tape-selection.json", tools / "replay.py", out / "acl-probe", executable])
        (out / "acl-probe").unlink()
        replay.subprocess = SimpleNamespace(Popen=launcher.popen)
        sys.argv = [str(tools / "replay.py"), "--native-exe", str(executable), "--out", str(out), *sys.argv[5:]]
        result = replay.main()
        if launcher.failed:
            raise RuntimeError("At least one candidate could not be launched under the isolated account.")
        print(f"Isolated candidate launches: {launcher.launched}", flush=True)
        return result

    return run_checked(worktree, replay_base_driver)


if __name__ == "__main__":
    try:
        status = main()
    except Exception as error:
        print(f"Isolated replay invocation failed: {error}", file=sys.stderr)
        status = 3  # The workflow accepts 1 and 2 as scenario outcomes, not launcher errors.
    raise SystemExit(status)
