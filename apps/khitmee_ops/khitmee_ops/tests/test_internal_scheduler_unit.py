"""Offline unit tests for khitmee_ops.api.internal_scheduler fail-closed auth & safety."""

from __future__ import annotations

import os
import sys
import types
import unittest
from pathlib import Path
from unittest import mock

APP_ROOT = Path(__file__).resolve().parents[2]
if str(APP_ROOT) not in sys.path:
	sys.path.insert(0, str(APP_ROOT))

from khitmee_ops.api import internal_scheduler as sched


class _FakePermissionError(Exception):
	pass


def _fake_frappe(*, site="bench-loadtest.localhost", user="Guest", headers=None):
	state = {"user": user, "user_history": [user]}

	class _Session:
		@property
		def user(self):
			return state["user"]

	def _set_user(new_user):
		state["user"] = new_user
		state["user_history"].append(new_user)

	def _throw(msg, exc=None):
		raise (exc or RuntimeError)(msg)

	req = types.SimpleNamespace(headers=dict(headers or {}))
	local = types.SimpleNamespace(site=site, request=req)
	return (
		types.SimpleNamespace(
			PermissionError=_FakePermissionError,
			session=_Session(),
			local=local,
			request=req,
			set_user=_set_user,
			throw=_throw,
			get_request_header=lambda k: req.headers.get(k),
		),
		state,
	)


class TestInternalSchedulerHook(unittest.TestCase):
	def test_rejects_unauthenticated_guest_and_wrong_token(self):
		fm, _ = _fake_frappe(user="Guest", headers={})
		with mock.patch.dict(os.environ, {"KHITMEE_PARITY_TOKEN": "test-secret-token-1234"}, clear=False):
			with self.assertRaises(_FakePermissionError):
				sched.authorize_internal_scheduler(fm)

		fm_bad, _ = _fake_frappe(user="Guest", headers={"X-Khitmee-Parity-Token": "wrong-token"})
		with mock.patch.dict(os.environ, {"KHITMEE_PARITY_TOKEN": "test-secret-token-1234"}, clear=False):
			with self.assertRaises(_FakePermissionError):
				sched.authorize_internal_scheduler(fm_bad)

	def test_fails_closed_when_no_token_configured_for_guest(self):
		fm, _ = _fake_frappe(user="Guest", headers={"X-Khitmee-Parity-Token": ""})
		with mock.patch.dict(os.environ, {}, clear=False):
			for key in ("KHITMEE_SCHEDULER_TOKEN", "KHITMEE_PARITY_TOKEN", "KHITMEE_ORACLE_AUTH"):
				os.environ.pop(key, None)
			with self.assertRaises(_FakePermissionError):
				sched.authorize_internal_scheduler(fm)

	def test_accepts_parity_token_bearer_and_oracle_auth_headers(self):
		with mock.patch.dict(
			os.environ,
			{
				"KHITMEE_SCHEDULER_TOKEN": "super-secret-sched-token-99",
				"KHITMEE_ORACLE_AUTH": "token key123:sec456",
			},
			clear=False,
		):
			fm1, _ = _fake_frappe(headers={"X-Khitmee-Parity-Token": "super-secret-sched-token-99"})
			self.assertEqual(sched.authorize_internal_scheduler(fm1), "token:x-khitmee-parity-token")

			fm2, _ = _fake_frappe(headers={"Authorization": "Bearer super-secret-sched-token-99"})
			self.assertEqual(sched.authorize_internal_scheduler(fm2), "token:bearer")

			fm3, _ = _fake_frappe(headers={"Authorization": "token key123:sec456"})
			self.assertEqual(sched.authorize_internal_scheduler(fm3), "token:oracle-auth")

			fm4, _ = _fake_frappe(user="Administrator", headers={})
			self.assertEqual(sched.authorize_internal_scheduler(fm4), "session:Administrator")

	def test_refuses_live_site_with_missing_weak_or_default_token(self):
		for live_site in ("khitmee.localhost", "shop.khitmee.localhost", "erp.khitmee.com", ""):
			for bad_tok in ("", "short", "khitmee-local-parity"):
				fm, _ = _fake_frappe(site=live_site, user="Administrator", headers={"X-Khitmee-Parity-Token": bad_tok})
				with mock.patch.dict(
					os.environ,
					{"KHITMEE_SCHEDULER_TOKEN": bad_tok, "KHITMEE_PARITY_TOKEN": "khitmee-local-parity"},
					clear=False,
				):
					with self.assertRaises(_FakePermissionError):
						sched.authorize_internal_scheduler(fm)

		fm_non_ascii, _ = _fake_frappe(site="erp.khitmee.com", user="Guest", headers={"Authorization": "Bearer café-token"})
		with mock.patch.dict(os.environ, {"KHITMEE_SCHEDULER_TOKEN": "prod-sched-token-32bytes-abcdef123456"}, clear=False):
			with self.assertRaises(_FakePermissionError):
				sched.authorize_internal_scheduler(fm_non_ascii)

		# Live site succeeds ONLY with explicit strong KHITMEE_SCHEDULER_TOKEN
		strong = "prod-sched-token-32bytes-abcdef123456"
		fm_ok, _ = _fake_frappe(site="khitmee.localhost", user="Guest", headers={"Authorization": f"Bearer {strong}"})
		with mock.patch.dict(os.environ, {"KHITMEE_SCHEDULER_TOKEN": strong}, clear=False):
			self.assertEqual(sched.authorize_internal_scheduler(fm_ok), "token:bearer")

	def test_run_as_administrator_always_restores_previous_user(self):
		fm, state = _fake_frappe(user="Guest")
		res = sched._run_as_administrator(fm, lambda: (fm.session.user, "done"))
		self.assertEqual(res, ("Administrator", "done"))
		self.assertEqual(state["user"], "Guest")
		self.assertEqual(state["user_history"], ["Guest", "Administrator", "Guest"])

		def _boom():
			raise ValueError("job failed")

		with self.assertRaises(ValueError):
			sched._run_as_administrator(fm, _boom)
		self.assertEqual(state["user"], "Guest")

	def test_repost_hook_enqueues_one_deduplicated_long_job(self):
		fm, state = _fake_frappe(user="Guest", headers={"X-Khitmee-Parity-Token": "test-secret-token-1234"})
		enqueued = []

		def enqueue(*args, **kwargs):
			enqueued.append((args, kwargs, fm.session.user))
			return object()

		fm.enqueue = enqueue
		with mock.patch.object(sched, "frappe", fm), mock.patch.dict(
			os.environ, {"KHITMEE_PARITY_TOKEN": "test-secret-token-1234"}, clear=False
		):
			result = sched.trigger_repost_entries()

		self.assertTrue(result["ok"])
		self.assertTrue(result["queued"])
		self.assertEqual(len(enqueued), 1)
		args, kwargs, actor_user = enqueued[0]
		self.assertEqual(
			args,
			("erpnext.stock.doctype.repost_item_valuation.repost_item_valuation.repost_entries",),
		)
		self.assertEqual(kwargs["queue"], "long")
		self.assertEqual(kwargs["timeout"], 3600)
		self.assertEqual(kwargs["job_id"], "khitmee_repost_entries")
		self.assertTrue(kwargs["deduplicate"])
		self.assertEqual(actor_user, "Administrator")
		self.assertEqual(state["user"], "Guest")

	def test_repost_hook_reports_duplicate_without_replacing_it(self):
		fm, _state = _fake_frappe(user="Administrator", headers={})
		fm.enqueue = mock.Mock(return_value=None)
		with mock.patch.object(sched, "frappe", fm):
			result = sched.trigger_repost_entries()

		self.assertTrue(result["ok"])
		self.assertFalse(result["queued"])
		fm.enqueue.assert_called_once()


if __name__ == "__main__":
	unittest.main()
