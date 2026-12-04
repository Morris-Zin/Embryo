"""Cross-platform crash-recoverable mutexes and resource leases (Windows + POSIX).

Pure Python 3.11+ stdlib. Never calls os.kill(pid, 0) on Windows.
"""

from __future__ import annotations

from collections.abc import Iterator
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import errno
import hashlib
import json
import math
import os
from pathlib import Path
import random
import re
import secrets
import socket
import stat
import sys
import time
from typing import Any, ClassVar

if sys.platform == "win32":
    import msvcrt
else:
    import fcntl

from . import EXIT_LEASE_CONFLICT

# Windows OpenProcess access rights: SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION
WIN_PROCESS_QUERY_SYNC = 0x00101000
WIN_ERROR_ACCESS_DENIED = 5
WIN_WAIT_TIMEOUT = 0x00000102
_LINUX_RESOURCE_LOCK_DIR = Path("/var/lock/autoloop")
_LOCAL_DOCKER_HOSTS = {
    "local",
    "unix:///run/docker.sock",
    "unix:///var/run/docker.sock",
    "npipe:////./pipe/docker_engine",
    "npipe:////./pipe/dockerdesktoplinuxengine",
}


class LeaseError(RuntimeError):
    exit_code = 1


class LeaseConflictError(LeaseError):
    exit_code = EXIT_LEASE_CONFLICT


class MutexTimeoutError(LeaseError):
    exit_code = EXIT_LEASE_CONFLICT


class _FILETIME(ctypes.Structure):
    _fields_: ClassVar[list[tuple[str, Any]]] = [
        ("dwLowDateTime", wintypes.DWORD),
        ("dwHighDateTime", wintypes.DWORD),
    ]


def _filetime_to_ns(ft: _FILETIME) -> int:
    ticks_100ns = (int(ft.dwHighDateTime) << 32) | int(ft.dwLowDateTime)
    return ticks_100ns * 100


class _DefaultWindowsAPI:
    """Thin ctypes wrapper around kernel32 so unit tests can mock it cleanly."""

    def __init__(self) -> None:
        self._kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        self._kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        self._kernel32.OpenProcess.restype = wintypes.HANDLE
        self._kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
        self._kernel32.WaitForSingleObject.restype = wintypes.DWORD
        self._kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        self._kernel32.CloseHandle.restype = wintypes.BOOL
        self._kernel32.GetProcessTimes.argtypes = [
            wintypes.HANDLE,
            ctypes.POINTER(_FILETIME),
            ctypes.POINTER(_FILETIME),
            ctypes.POINTER(_FILETIME),
            ctypes.POINTER(_FILETIME),
        ]
        self._kernel32.GetProcessTimes.restype = wintypes.BOOL
        self._kernel32.GetCurrentProcess.argtypes = []
        self._kernel32.GetCurrentProcess.restype = wintypes.HANDLE

    def open_process(self, access: int, inherit: bool, pid: int) -> tuple[int, int]:
        ctypes.set_last_error(0)
        handle = self._kernel32.OpenProcess(access, inherit, int(pid))
        err = ctypes.get_last_error()
        return int(handle or 0), int(err)

    def wait_for_single_object(self, handle: int, timeout_ms: int) -> int:
        return int(self._kernel32.WaitForSingleObject(handle, timeout_ms))

    def get_process_creation_ns(self, handle: int) -> int | None:
        creation = _FILETIME()
        exit_time = _FILETIME()
        kernel_time = _FILETIME()
        user_time = _FILETIME()
        ok = self._kernel32.GetProcessTimes(
            handle,
            ctypes.byref(creation),
            ctypes.byref(exit_time),
            ctypes.byref(kernel_time),
            ctypes.byref(user_time),
        )
        if not ok:
            return None
        return _filetime_to_ns(creation)

    def get_current_process_creation_ns(self) -> int | None:
        handle = self._kernel32.GetCurrentProcess()
        return self.get_process_creation_ns(int(handle))

    def close_handle(self, handle: int) -> None:
        if handle:
            self._kernel32.CloseHandle(handle)


_WIN_API_SINGLETON: _DefaultWindowsAPI | None = None


def _get_win_api() -> _DefaultWindowsAPI:
    global _WIN_API_SINGLETON
    if _WIN_API_SINGLETON is None:
        _WIN_API_SINGLETON = _DefaultWindowsAPI()
    return _WIN_API_SINGLETON


def _git_common_dir(repo: Path) -> Path:
    from .guard import _run_git

    git_dir = repo / ".git"
    if (
        not (os.environ.get("GIT_DIR") or os.environ.get("GIT_COMMON_DIR"))
        and (git_dir / "HEAD").is_file()
        and not (git_dir / "commondir").exists()
    ):
        return git_dir.resolve()
    result = _run_git(repo, ["rev-parse", "--path-format=absolute", "--git-common-dir"], check=False)
    if result.returncode:
        raise LeaseError("cannot determine the Git common directory; set AUTOLOOP_LOCK_DIR explicitly")
    return Path(os.fsdecode(result.stdout.rstrip(b"\r\n"))).resolve()


def default_lock_dir(repo: Path | None = None) -> Path:
    """Location for repository checkpoint mutexes."""
    override = os.environ.get("AUTOLOOP_LOCK_DIR") or os.environ.get("AUTOLOOP_SHARED_LOCK_DIR")
    if override:
        return Path(override).resolve()
    return _git_common_dir(repo if repo is not None else Path(__file__).resolve().parents[2]) / "autoloop-locks"


def _is_wsl() -> bool:
    return sys.platform.startswith("linux") and bool(
        os.environ.get("WSL_DISTRO_NAME")
        or Path("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
        or "microsoft" in os.uname().release.lower()
    )


def _pid_namespace() -> str:
    if _is_wsl():
        return "wsl:" + os.environ.get("WSL_DISTRO_NAME", "unknown")
    return sys.platform


def _windows_program_data() -> Path:
    # CSIDL_COMMON_APPDATA. Ask Windows rather than using a shell override.
    buffer = ctypes.create_unicode_buffer(260)
    if ctypes.windll.shell32.SHGetFolderPathW(None, 0x23, None, 0, buffer) or not buffer.value:
        raise LeaseError("cannot locate Windows ProgramData for the resource lease authority")
    return Path(buffer.value)


def resource_lock_dir() -> Path:
    """Fixed host authority, independent of Git and checkpoint lock overrides."""
    if _is_wsl():
        raise LeaseError(
            "WSL resource leases must use the Windows authority: run python.exe tools/autoloop/cli.py lease … "
            "through Windows interop or PowerShell. Use a token and TTL for WSL holders."
        )
    if sys.platform == "win32":
        return (_windows_program_data() / "autoloop" / "locks").resolve()
    return _LINUX_RESOURCE_LOCK_DIR.resolve()


def coordinator_store_dir(store: str, *, lock_dir: Path | None = None) -> Path:
    """Locate a coordinator ledger alongside the host lease and receipts stores."""
    locks = (lock_dir if lock_dir is not None else resource_lock_dir()).resolve()
    return (locks.parent if sys.platform == "win32" else locks) / store


def resource_lease_key(
    resource: str, *, compose_project: str | None = None, docker_host: str | None = None,
) -> str:
    """Qualify Docker resources by endpoint and project, with a shared legacy default."""
    scoped = compose_project is not None or docker_host is not None
    if resource == "host-timing" and scoped:
        raise LeaseError("host-timing is host-wide and cannot be scoped to a Docker stack")
    if not scoped and resource != "khitmee-perf":
        return resource
    project = (compose_project if compose_project is not None else resource).strip()
    host = (docker_host if docker_host is not None else "local").strip()
    if not resource or not project or not host:
        raise LeaseError("resource, compose project, and Docker host must be non-empty")
    if host.lower() in _LOCAL_DOCKER_HOSTS:
        host = "local"
    return "docker:" + json.dumps([resource, host, project], separators=(",", ":"))


def resource_key_hash(resource: str) -> str:
    return hashlib.sha256(resource.encode("utf-8")).hexdigest()


def get_process_start_ns(pid: int | None = None, *, _win_api: Any = None) -> int | None:
    if sys.platform == "win32" or _win_api is not None:
        api = _win_api or _get_win_api()
        if pid is None or pid == os.getpid():
            return api.get_current_process_creation_ns()
        handle, _err = api.open_process(WIN_PROCESS_QUERY_SYNC, False, pid)
        if not handle:
            return None
        try:
            return api.get_process_creation_ns(handle)
        finally:
            api.close_handle(handle)
    target_pid = os.getpid() if pid is None else int(pid)
    stat_path = Path(f"/proc/{target_pid}/stat")
    try:
        raw = stat_path.read_text(encoding="utf-8")
        # Field 22 (0-indexed after comm closing ')': index 19) is starttime in clock ticks.
        after_comm = raw.rsplit(")", 1)[1].split()
        return int(after_comm[19])
    except (OSError, IndexError, ValueError):
        return None


def is_pid_alive(
    pid: int,
    host: str,
    process_start_ns: int | None = None,
    *,
    _win_api: Any = None,
    _platform: str | None = None,
) -> bool | None:
    """Return True if alive, False if provably dead, or None if host differs."""
    if host != socket.gethostname():
        return None
    if not isinstance(pid, int) or pid <= 0:
        return False

    platform = _platform or sys.platform
    if platform == "win32" or _win_api is not None:
        # NEVER call os.kill(pid, 0) on Windows.
        api = _win_api or _get_win_api()
        handle, err = api.open_process(WIN_PROCESS_QUERY_SYNC, False, pid)
        if not handle:
            if err == WIN_ERROR_ACCESS_DENIED:
                return True
            return False
        try:
            wait_result = api.wait_for_single_object(handle, 0)
            if wait_result != WIN_WAIT_TIMEOUT:
                return False
            if process_start_ns is not None:
                actual_start_ns = api.get_process_creation_ns(handle)
                if actual_start_ns is not None and actual_start_ns != process_start_ns:
                    return False
            return True
        finally:
            api.close_handle(handle)

    # POSIX path (same host only).
    try:
        os.kill(pid, 0)
    except PermissionError:
        return True
    except ProcessLookupError:
        return False
    except OSError:
        return False

    if process_start_ns is not None:
        actual = get_process_start_ns(pid)
        if actual is not None and actual != process_start_ns:
            return False
    return True


def json_file_bytes(payload: dict[str, Any]) -> bytes:
    return (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")


def atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    raw = json_file_bytes(payload)
    tmp_name = f".{path.name}.{os.getpid()}.{secrets.token_hex(6)}.tmp"
    tmp_path = path.parent / tmp_name
    fd = os.open(str(tmp_path), os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(raw)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(str(tmp_path), str(path))
    except Exception:
        try:
            tmp_path.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def _read_json_or_none(path: Path) -> tuple[dict[str, Any] | None, bool]:
    """Return (data, exists_and_corrupt_or_empty)."""
    try:
        raw = path.read_bytes()
    except FileNotFoundError:
        return None, False
    if not raw.strip():
        return None, True
    try:
        parsed = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        return None, True
    if not isinstance(parsed, dict):
        return None, True
    return parsed, False


@contextmanager
def acquire_mutex(
    mutex_path: Path,
    *,
    timeout_s: float = 10.0,
    stale_after_s: float = 30.0,
    empty_grace_s: float = 0.25,
    _win_api: Any = None,
) -> Iterator[None]:
    """Cross-platform crash-safe OS kernel mutex (Windows msvcrt.locking / POSIX fcntl.flock).

    Never unlinks `mutex_path`, eliminating stale-lock unlink races. The OS kernel
    automatically releases the lock upon handle closure or process termination.
    """
    _ = (stale_after_s, empty_grace_s, _win_api)
    mutex_path.parent.mkdir(parents=True, exist_ok=True)
    deadline = time.monotonic() + max(0.05, float(timeout_s))
    fd: int | None = None

    while True:
        cand_fd = os.open(str(mutex_path), os.O_CREAT | os.O_RDWR, 0o600)
        locked = False
        try:
            if sys.platform == "win32":
                os.lseek(cand_fd, 0, os.SEEK_SET)
                msvcrt.locking(cand_fd, msvcrt.LK_NBLCK, 1)
            else:
                fcntl.flock(cand_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            locked = True
            fd = cand_fd
            break
        except (OSError, PermissionError, BlockingIOError) as exc:
            err_no = getattr(exc, "errno", None)
            if sys.platform != "win32" and err_no not in (errno.EAGAIN, errno.EACCES, None):
                raise
        finally:
            if not locked:
                try:
                    os.close(cand_fd)
                except OSError:
                    pass

        if time.monotonic() >= deadline:
            raise MutexTimeoutError(f"timed out waiting for mutex {mutex_path.name}")
        time.sleep(random.uniform(0.005, 0.025))

    try:
        yield
    finally:
        if fd is not None:
            try:
                if sys.platform == "win32":
                    os.lseek(fd, 0, os.SEEK_SET)
                    msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
                else:
                    fcntl.flock(fd, fcntl.LOCK_UN)
            except OSError:
                pass
            finally:
                try:
                    os.close(fd)
                except OSError:
                    pass


def _lease_paths(resource: str, lock_dir: Path | None = None) -> tuple[Path, Path]:
    base_dir = lock_dir or resource_lock_dir()
    digest = resource_key_hash(resource_lease_key(resource))
    return base_dir / f"{digest}.lease.json", base_dir / f"{digest}.mutex"


def _is_lease_reclaimable(
    lease: dict[str, Any],
    now: float,
    *,
    _win_api: Any = None,
) -> bool:
    expires_at = lease.get("expires_at")
    if not isinstance(expires_at, (int, float)) or now >= float(expires_at):
        return True
    namespace = _pid_namespace()
    if lease.get("pid_namespace") != namespace or namespace == "wsl:unknown":
        return False
    pid = lease.get("pid")
    host = lease.get("host")
    start_ns = lease.get("process_start_ns")
    if isinstance(pid, int) and isinstance(host, str):
        alive = is_pid_alive(pid, host, start_ns if isinstance(start_ns, int) else None, _win_api=_win_api)
        if alive is False:
            return True
    return False


def read_lease(resource: str, *, lock_dir: Path | None = None) -> dict[str, Any] | None:
    lease_path, _ = _lease_paths(resource, lock_dir)
    data, _ = _read_json_or_none(lease_path)
    return data


def lease_status(resource: str, *, lock_dir: Path | None = None) -> dict[str, Any]:
    lease_path, mutex_path = _lease_paths(resource, lock_dir)
    with acquire_mutex(mutex_path):
        lease, corrupt = _read_json_or_none(lease_path)
        if corrupt:
            raise LeaseError(f"lease metadata is corrupt for {resource!r}")
        active = lease is not None and not _is_lease_reclaimable(lease, time.time())
        holder = {key: value for key, value in lease.items() if key != "token"} if lease else None
        return {
            "resource": resource, "resource_key": resource_lease_key(resource),
            "authority_path": str(lease_path.parent), "active": active, "holder": holder,
        }


def acquire_lease(
    resource: str,
    owner: str,
    *,
    ttl_s: float = 300.0,
    holder_pid: int | None = None,
    token: str | None = None,
    lock_dir: Path | None = None,
    timeout_s: float = 10.0,
    stale_mutex_s: float = 30.0,
    empty_grace_s: float = 0.25,
    _win_api: Any = None,
) -> dict[str, Any]:
    if not resource or not owner:
        raise LeaseError("resource and owner must be non-empty")
    if not math.isfinite(ttl_s) or ttl_s <= 0:
        raise LeaseError("ttl_s must be positive")
    host = socket.gethostname()
    recorded_pid: int | None = None
    recorded_start_ns: int | None = None
    if holder_pid is not None:
        recorded_pid = int(holder_pid)
        if recorded_pid <= 0:
            raise LeaseError("holder_pid must be a positive integer")
        if is_pid_alive(recorded_pid, host, _win_api=_win_api) is False:
            raise LeaseError(f"holder_pid {recorded_pid} is not alive")
        recorded_start_ns = get_process_start_ns(recorded_pid, _win_api=_win_api)

    lease_path, mutex_path = _lease_paths(resource, lock_dir)
    with acquire_mutex(
        mutex_path,
        timeout_s=timeout_s,
        stale_after_s=stale_mutex_s,
        empty_grace_s=empty_grace_s,
        _win_api=_win_api,
    ):
        now = time.time()
        existing, corrupt = _read_json_or_none(lease_path)
        reclaimed = False
        if corrupt:
            # Crash recovery: 0-byte or half-written lease file from crashed creator.
            lease_path.unlink(missing_ok=True)
            reclaimed = True
        elif existing is not None:
            if _is_lease_reclaimable(existing, now, _win_api=_win_api):
                reclaimed = True
            elif (
                token is not None
                and existing.get("token") == token
                and existing.get("owner") == owner
                and existing.get("host") == host
                and (recorded_pid is None or existing.get("pid") == recorded_pid)
            ):
                # Idempotent re-acquire requires proving ownership with the existing lease token.
                existing["renewed_at"] = now
                existing["expires_at"] = now + float(ttl_s)
                atomic_write_json(lease_path, existing)
                return existing
            else:
                raise LeaseConflictError(
                    f"resource {resource!r} is leased by {existing.get('owner')!r} "
                    f"(pid={existing.get('pid')}, host={existing.get('host')})"
                )

        lease = {
            "resource": resource,
            "resource_hash": resource_key_hash(resource_lease_key(resource)),
            "owner": owner,
            "pid": recorded_pid,
            "host": host,
            "pid_namespace": _pid_namespace(),
            "process_start_ns": recorded_start_ns,
            "acquired_at": now,
            "renewed_at": now,
            "expires_at": now + float(ttl_s),
            "token": secrets.token_hex(12),
            "reclaimed_previous": reclaimed,
        }
        atomic_write_json(lease_path, lease)
        return lease


def renew_lease(
    resource: str,
    owner: str,
    *,
    ttl_s: float = 300.0,
    lock_dir: Path | None = None,
    token: str | None = None,
    timeout_s: float = 10.0,
    _win_api: Any = None,
) -> dict[str, Any]:
    if not math.isfinite(ttl_s) or ttl_s <= 0:
        raise LeaseError("ttl_s must be positive")
    lease_path, mutex_path = _lease_paths(resource, lock_dir)
    with acquire_mutex(mutex_path, timeout_s=timeout_s, _win_api=_win_api):
        existing, corrupt = _read_json_or_none(lease_path)
        if corrupt or existing is None:
            raise LeaseConflictError(f"no active lease exists for {resource!r}")
        now = time.time()
        if _is_lease_reclaimable(existing, now, _win_api=_win_api):
            raise LeaseConflictError(f"lease for {resource!r} is expired or bound holder exited")
        if existing.get("owner") != owner:
            raise LeaseConflictError(
                f"cannot renew lease for {resource!r}: owned by {existing.get('owner')!r}, not {owner!r}"
            )
        if not token or existing.get("token") != token:
            raise LeaseConflictError(f"lease token mismatch or missing token for {resource!r}")
        existing["renewed_at"] = now
        existing["expires_at"] = now + float(ttl_s)
        atomic_write_json(lease_path, existing)
        return existing


def release_lease(
    resource: str,
    owner: str | None = None,
    *,
    lock_dir: Path | None = None,
    token: str | None = None,
    timeout_s: float = 10.0,
    _win_api: Any = None,
) -> bool:
    lease_path, mutex_path = _lease_paths(resource, lock_dir)
    with acquire_mutex(mutex_path, timeout_s=timeout_s, _win_api=_win_api):
        existing, corrupt = _read_json_or_none(lease_path)
        if corrupt:
            lease_path.unlink(missing_ok=True)
            return True
        if existing is None:
            return False
        if owner is not None and existing.get("owner") != owner:
            raise LeaseConflictError(
                f"cannot release lease for {resource!r}: owned by {existing.get('owner')!r}, not {owner!r}"
            )
        if not token or existing.get("token") != token:
            raise LeaseConflictError(f"lease token mismatch or missing token for {resource!r}")
        lease_path.unlink(missing_ok=True)
        return True


_LEASE_GENERATION_FIELDS = (
    "resource", "resource_hash", "owner", "pid", "host", "pid_namespace",
    "process_start_ns", "acquired_at", "token", "reclaimed_previous",
)
_LEASE_RECORD_FIELDS = frozenset((*_LEASE_GENERATION_FIELDS, "renewed_at", "expires_at"))
_MAX_LEASE_RECORD_BYTES = 65536


def lease_generation(lease: dict[str, Any]) -> str:
    """Identify an acquisition from its private acquire result, even after renewal."""
    facts = {key: lease[key] for key in _LEASE_GENERATION_FIELDS}
    facts["resource"] = resource_lease_key(facts["resource"])
    return hashlib.sha256(b"autoloop-lease-generation-v1\0" + json_file_bytes(facts)).hexdigest()


def _unique_lease_fields(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate lease fields")
    return fields


def _strict_file_identity(status: os.stat_result, *, compare_path_to_handle: bool = False) -> tuple[int, ...]:
    if (
        not stat.S_ISREG(status.st_mode)
        or getattr(status, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
        or status.st_nlink != 1
        or not 0 < status.st_size <= _MAX_LEASE_RECORD_BYTES
    ):
        raise LeaseConflictError("lease metadata must be a bounded, single-link regular file")
    timestamp = status.st_ctime_ns
    if compare_path_to_handle and sys.platform == "win32":
        # Windows CPython can report creation time via lstat and change time via
        # fstat for the same file. Older versions use ctime for creation time.
        timestamp = getattr(status, "st_birthtime_ns", timestamp)
    return status.st_dev, status.st_ino, status.st_size, timestamp, status.st_mtime_ns


def _strict_lease_record(lease_path: Path) -> tuple[dict[str, Any], str, tuple[int, ...]]:
    try:
        path_status = lease_path.lstat()
        path_identity = _strict_file_identity(path_status, compare_path_to_handle=True)
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        flags |= getattr(os, "O_BINARY", 0)
        with os.fdopen(os.open(lease_path, flags), "rb") as handle:
            opened = os.fstat(handle.fileno())
            if _strict_file_identity(opened, compare_path_to_handle=True) != path_identity:
                raise LeaseConflictError("lease metadata changed while opening it")
            raw = handle.read(_MAX_LEASE_RECORD_BYTES + 1)
            if (
                len(raw) != opened.st_size
                or _strict_file_identity(os.fstat(handle.fileno())) != _strict_file_identity(opened)
            ):
                raise LeaseConflictError("lease metadata changed while reading it")
        record = json.loads(raw.decode("utf-8"), object_pairs_hook=_unique_lease_fields)
    except FileNotFoundError:
        raise LeaseConflictError("no lease exists to receipt") from None
    except (ValueError, RecursionError):
        raise LeaseConflictError("lease metadata is corrupt") from None

    if (
        not isinstance(record, dict)
        or record.keys() != _LEASE_RECORD_FIELDS
        or any(not isinstance(record[key], str) or not record[key] for key in (
            "resource", "resource_hash", "owner", "host", "pid_namespace", "token"
        ))
        or not re.fullmatch(r"[0-9a-f]{24}", record["token"])
        or type(record["reclaimed_previous"]) is not bool
        or any(type(record[key]) is not float or not math.isfinite(record[key]) for key in (
            "acquired_at", "renewed_at", "expires_at"
        ))
        or not 0 < record["acquired_at"] <= record["renewed_at"] < record["expires_at"]
    ):
        raise LeaseConflictError("lease metadata is corrupt")
    return record, hashlib.sha256(raw).hexdigest(), _strict_file_identity(path_status)


def _receipt_holder_evidence(lease: dict[str, Any]) -> str:
    pid = lease["pid"]
    start = lease["process_start_ns"]
    if pid is None and start is None:
        return "token-only"
    if type(pid) is not int or pid <= 0 or type(start) is not int or start <= 0:
        raise LeaseConflictError("lease has no verifiable process generation")
    namespace = _pid_namespace()
    host = lease["host"]
    if (
        namespace == "wsl:unknown"
        or lease["pid_namespace"] != namespace
        or host != socket.gethostname()
        or is_pid_alive(pid, host, start) is not True
        or get_process_start_ns(pid) != start
    ):
        raise LeaseConflictError("lease holder's local PID and process start could not be verified")
    return "local-pid-start-observed"


def release_lease_with_receipt(
    resource: str,
    owner: str,
    *,
    token: str,
    generation: str,
    lock_dir: Path | None = None,
    timeout_s: float = 10.0,
) -> dict[str, Any]:
    """Authenticate and observe one release at the cooperative local authority.

    The receipt is unsigned. PID evidence describes a local observation of the
    recorded PID and process start. A token-only holder claims no process.
    """
    if not owner or not isinstance(token, str) or not re.fullmatch(r"[0-9a-f]{24}", token):
        raise LeaseConflictError("an owner and original lease token are required")
    if not isinstance(generation, str) or not re.fullmatch(r"[0-9a-f]{64}", generation):
        raise LeaseConflictError("the expected lease generation must be a lowercase SHA-256")
    resource_key = resource_lease_key(resource)
    lease_path, mutex_path = _lease_paths(resource_key, lock_dir)
    with acquire_mutex(mutex_path, timeout_s=timeout_s):
        lease, lease_sha256, identity = _strict_lease_record(lease_path)
        if (
            resource_lease_key(lease["resource"]) != resource_key
            or lease["resource_hash"] != resource_key_hash(resource_key)
        ):
            raise LeaseConflictError("lease metadata has the wrong resource scope")
        if (
            owner != lease["owner"]
            or not secrets.compare_digest(token, lease["token"])
            or not secrets.compare_digest(generation, lease_generation(lease))
        ):
            raise LeaseConflictError("lease owner, token, or generation does not match")
        holder_evidence = _receipt_holder_evidence(lease)
        if _strict_file_identity(lease_path.lstat()) != identity:
            raise LeaseConflictError("lease metadata changed before release")
        validated_at = time.time()
        if not lease["renewed_at"] <= validated_at < lease["expires_at"]:
            raise LeaseConflictError("lease is expired or the authority clock moved backwards")
        lease_path.unlink()
        released_at = time.time()
        if not validated_at <= released_at < lease["expires_at"]:
            raise LeaseConflictError("lease was removed without a valid release observation window")
        return {
            "schema_version": "autoloop-lease-release-v1",
            "released": True,
            "resource_key": resource_key,
            "owner": owner,
            "generation": generation,
            "lease_sha256": lease_sha256,
            "holder_evidence": holder_evidence,
            "acquired_at": lease["acquired_at"],
            "renewed_at": lease["renewed_at"],
            "expires_at": lease["expires_at"],
            "validated_at": validated_at,
            "released_at": released_at,
        }
