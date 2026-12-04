"""Offline controls for the opt-in resource release receipt."""

import hashlib
import io
import json
import os
import tempfile
import unittest
from contextlib import contextmanager, redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

from autoloop import EXIT_LEASE_CONFLICT
from autoloop.cli import main
from autoloop.leases import (
    LeaseConflictError,
    acquire_lease,
    acquire_mutex,
    atomic_write_json,
    lease_generation,
    release_lease,
    release_lease_with_receipt,
    renew_lease,
    resource_key_hash,
    resource_lease_key,
)


class StrictLeaseReceiptTests(unittest.TestCase):
    def setUp(self):
        self.lock_dir = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.resource = "khitmee-perf"
        self.owner = "seasonal-controller"
        self.key = resource_lease_key(self.resource)
        self.path = self.lock_dir / f"{resource_key_hash(self.key)}.lease.json"

    def acquire(self):
        return acquire_lease(self.resource, self.owner, lock_dir=self.lock_dir)

    def strict_release(self, lease, **overrides):
        arguments = {
            "resource": self.key,
            "owner": self.owner,
            "generation": lease_generation(lease),
            "token": lease["token"],
            "lock_dir": self.lock_dir,
        }
        return release_lease_with_receipt(**(arguments | overrides))

    def test_release_binds_original_generation_and_latest_exact_bytes_without_token(self):
        lease = self.acquire()
        renewed = renew_lease(self.key, self.owner, token=lease["token"], lock_dir=self.lock_dir)
        # The digest must cover the file's exact bytes, including CRLF.
        raw = self.path.read_bytes().replace(b"\n", b"\r\n")
        self.path.write_bytes(raw)
        generation = lease_generation(lease)
        self.assertEqual(lease_generation(renewed), generation)
        self.assertEqual(lease_generation({**renewed, "resource": self.key}), generation)
        with patch("autoloop.leases.is_pid_alive", side_effect=AssertionError("token-only holder")):
            receipt = self.strict_release(lease)
        self.assertEqual(receipt["schema_version"], "autoloop-lease-release-v1")
        self.assertEqual(receipt["resource_key"], self.key)
        self.assertEqual(receipt["owner"], self.owner)
        self.assertEqual(receipt["generation"], generation)
        self.assertEqual(receipt["lease_sha256"], hashlib.sha256(raw).hexdigest())
        self.assertEqual(receipt["holder_evidence"], "token-only")
        self.assertEqual(receipt["acquired_at"], lease["acquired_at"])
        self.assertEqual(receipt["renewed_at"], renewed["renewed_at"])
        self.assertLessEqual(renewed["renewed_at"], receipt["validated_at"])
        self.assertLessEqual(receipt["validated_at"], receipt["released_at"])
        self.assertLess(receipt["released_at"], renewed["expires_at"])
        self.assertTrue(receipt["released"])
        self.assertNotIn(lease["token"], json.dumps(receipt))
        self.assertFalse(self.path.exists())
        with self.assertRaisesRegex(LeaseConflictError, "no lease exists"):
            self.strict_release(lease)
        self.assertFalse(release_lease(self.key, self.owner, token=lease["token"], lock_dir=self.lock_dir))

    def test_owner_token_and_malformed_generation_do_not_remove_current_lease(self):
        original = self.acquire()
        self.strict_release(original)
        current = self.acquire()
        saved = self.path.read_bytes()
        for override in (
            {"owner": "wrong-owner"},
            {"token": original["token"]},
            {"generation": ""},
        ):
            with self.subTest(override=next(iter(override))):
                with self.assertRaises(LeaseConflictError):
                    self.strict_release(current, **override)
                self.assertEqual(self.path.read_bytes(), saved)

    def test_old_generation_with_current_token_is_refused(self):
        original = self.acquire()
        self.strict_release(original)
        with patch("autoloop.leases.time.time", return_value=original["acquired_at"]):
            current = self.acquire()
        self.assertEqual({**original, "token": current["token"]}, current)
        with self.assertRaisesRegex(LeaseConflictError, "owner, token, or generation"):
            self.strict_release(current, generation=lease_generation(original))
        self.assertEqual(json.loads(self.path.read_bytes()), current)

    def test_generation_replaced_before_lock_is_read_only_after_lock(self):
        original = self.acquire()
        successor = acquire_lease(self.key, self.owner, lock_dir=self.lock_dir / "other-authority")

        @contextmanager
        def transfer_before_release(mutex_path, **options):
            with acquire_mutex(mutex_path, **options):
                atomic_write_json(self.path, successor)
                yield

        with (
            patch("autoloop.leases.acquire_mutex", side_effect=transfer_before_release),
            self.assertRaisesRegex(LeaseConflictError, "owner, token, or generation"),
        ):
            self.strict_release(original)
        self.assertEqual(json.loads(self.path.read_bytes()), successor)

    def test_corrupt_scope_shape_and_duplicate_fields_fail_closed(self):
        original = self.acquire()
        saved = self.path.read_bytes()
        for bad in (
            b"{",
            b"\xff",
            saved.replace(b'{', b'{"owner":"duplicate",', 1),
            json.dumps({**original, "resource": "different-scope"}).encode(),
            json.dumps({**original, "resource_hash": "f" * 64}).encode(),
            json.dumps({**original, "expires_at": float("inf")}).encode(),
            json.dumps({**original, "pid": None, "process_start_ns": 10}).encode(),
        ):
            self.path.write_bytes(bad)
            with self.assertRaises(LeaseConflictError):
                self.strict_release(original)
            self.assertEqual(self.path.read_bytes(), bad)
        self.path.write_bytes(b"{")
        self.assertTrue(release_lease(self.key, self.owner, token=original["token"], lock_dir=self.lock_dir))

    def test_symlink_to_valid_record_is_not_release_evidence(self):
        lease = self.acquire()
        target = self.path.with_suffix(".target")
        self.path.rename(target)
        try:
            self.path.symlink_to(target)
        except (NotImplementedError, OSError):
            self.skipTest("filesystem does not support this symlink")
        with self.assertRaisesRegex(LeaseConflictError, "bounded, single-link regular file"):
            self.strict_release(lease)
        self.assertTrue(self.path.is_symlink())
        self.assertEqual(json.loads(target.read_bytes()), lease)

    def test_hard_link_to_valid_record_is_not_release_evidence(self):
        lease = self.acquire()
        target = self.path.with_suffix(".target")
        try:
            os.link(self.path, target)
        except (NotImplementedError, OSError):
            self.skipTest("filesystem does not support this hard link")
        with self.assertRaisesRegex(LeaseConflictError, "bounded, single-link regular file"):
            self.strict_release(lease)
        self.assertTrue(self.path.samefile(target))

    @unittest.skipUnless(hasattr(os, "mkfifo"), "POSIX FIFO test")
    def test_fifo_fails_before_open(self):
        lease = self.acquire()
        self.path.unlink()
        os.mkfifo(self.path)
        real_open = os.open

        def refuse_fifo(path, *args):
            self.assertNotEqual(path, self.path)
            return real_open(path, *args)

        with (
            patch("autoloop.leases.os.open", side_effect=refuse_fifo),
            self.assertRaisesRegex(LeaseConflictError, "bounded, single-link regular file"),
        ):
            self.strict_release(lease)

    def test_oversized_valid_json_is_not_release_evidence(self):
        lease = self.acquire()
        raw = self.path.read_bytes() + b" " * 65536
        self.path.write_bytes(raw)
        with self.assertRaisesRegex(LeaseConflictError, "bounded, single-link regular file"):
            self.strict_release(lease)
        self.assertEqual(self.path.stat().st_size, len(raw))

    def test_identical_replacement_before_unlink_is_refused(self):
        lease = self.acquire()
        raw = self.path.read_bytes()

        def replace_record(record):
            atomic_write_json(self.path, record)
            return "token-only"

        with (
            patch("autoloop.leases._receipt_holder_evidence", side_effect=replace_record),
            self.assertRaisesRegex(LeaseConflictError, "changed before release"),
        ):
            self.strict_release(lease)
        self.assertEqual(self.path.read_bytes(), raw)

    def test_expired_or_rollback_clock_rejects_before_unlink(self):
        lease = self.acquire()
        saved = self.path.read_bytes()
        for now in (lease["expires_at"], lease["renewed_at"] - 1):
            with (
                patch("autoloop.leases.time.time", return_value=now),
                self.assertRaisesRegex(LeaseConflictError, "expired or the authority clock"),
            ):
                self.strict_release(lease)
            self.assertEqual(self.path.read_bytes(), saved)

    def test_expiry_crossing_during_removal_yields_no_receipt(self):
        lease = self.acquire()
        with (
            patch("autoloop.leases.time.time", side_effect=[lease["renewed_at"], lease["expires_at"]]),
            self.assertRaisesRegex(LeaseConflictError, "removed without"),
        ):
            self.strict_release(lease)
        self.assertFalse(self.path.exists())

    def test_local_process_requires_positive_pid_and_exact_observed_start(self):
        lease = self.acquire()
        lease.update(pid=739, process_start_ns=823)
        atomic_write_json(self.path, lease)
        with (
            patch("autoloop.leases.is_pid_alive", return_value=True),
            patch("autoloop.leases.get_process_start_ns", return_value=824),
            self.assertRaisesRegex(LeaseConflictError, "local PID and process start"),
        ):
            self.strict_release(lease)
        self.assertTrue(self.path.exists())
        with (
            patch("autoloop.leases.is_pid_alive", return_value=True),
            patch("autoloop.leases.get_process_start_ns", return_value=823) as observed,
        ):
            self.assertEqual(self.strict_release(lease)["holder_evidence"], "local-pid-start-observed")
        observed.assert_called_once_with(739)

    def test_cli_strict_and_legacy_outputs_and_exit_codes(self):
        base = ["lease", "release", "--resource", self.resource, "--compose-project", "test-project"]
        key = resource_lease_key(self.resource, compose_project="test-project")
        lease = acquire_lease(key, self.owner, lock_dir=self.lock_dir)
        args = [*base, "--owner", self.owner, "--token", lease["token"]]
        strict = [*args, "--receipt-generation", lease_generation(lease)]

        def run(arguments):
            stdout, stderr = io.StringIO(), io.StringIO()
            with (
                patch("autoloop.cli.resource_lock_dir", return_value=self.lock_dir),
                redirect_stdout(stdout),
                redirect_stderr(stderr),
            ):
                exit_code = main(arguments)
            self.assertNotIn(lease["token"], stdout.getvalue() + stderr.getvalue())
            return exit_code, json.loads(stdout.getvalue() or "{}")

        self.assertEqual(run([*args, "--receipt-generation", ""]), (EXIT_LEASE_CONFLICT, {}))
        exit_code, receipt = run(strict)
        self.assertEqual(exit_code, 0)
        self.assertEqual(receipt["resource_key"], key)
        self.assertEqual(run(strict), (EXIT_LEASE_CONFLICT, {}))
        self.assertEqual(run(args), (0, {"released": False}))
        self.assertEqual(run(["lease", "status", "--resource", key, "--receipt-generation", "x"]), (1, {}))
