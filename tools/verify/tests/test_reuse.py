from __future__ import annotations

import sys
import unittest
from dataclasses import fields, replace
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from autoloop.verification.cache import CheckCache

from verify.adapters.autoloop_cache import AutoloopCacheStore
from verify.kernel.model import LawKind, LawResult, LawSpec, Outcome, Tier
from verify.kernel.reuse import (
	MemoryStore,
	ReuseKey,
	law_key_digest,
	order_by_trace,
	reuse_eligible,
	reuse_or_run,
)


def law_spec(**changes) -> LawSpec:
	values = {
		"id": "test.offline",
		"kind": LawKind.INVARIANT,
		"func": lambda ctx: None,
	}
	values.update(changes)
	return LawSpec(**values)


def reuse_key() -> ReuseKey:
	return ReuseKey(
		code_tree="tree",
		tooling_digest="tooling",
		judge_manifest_digest="manifest",
		argv=("python", "tools/verify", "run"),
		interpreter="python-3.11",
		deps_lock_digest="deps",
		env=(("CI", "true"),),
		platform="windows-x86_64",
		schema_version=1,
		extra_inputs=(("fixture.json", "fixture-digest"),),
	)


def result(outcome: Outcome = Outcome.PASS) -> LawResult:
	return LawResult(law_id="test.offline", outcome=outcome, examples=3)


class RecordingStore:
	def __init__(self, initial=None):
		self.results = dict(initial or {})
		self.calls = []

	def get(self, key_digest):
		self.calls.append(("get", key_digest))
		return self.results.get(key_digest)

	def put(self, key_digest, stored_result):
		self.calls.append(("put", key_digest, stored_result.outcome))
		self.results[key_digest] = stored_result


class ReuseTests(unittest.TestCase):
	def test_live_bench_and_nightly_never_consult_store(self):
		cases = (
			("live", law_spec(live=True), Tier.EDIT),
			("needs_bench", law_spec(needs_bench=True), Tier.EDIT),
			("nightly", law_spec(), Tier.NIGHTLY),
		)
		for name, spec, tier in cases:
			with self.subTest(case=name):
				store = RecordingStore({reuse_key().digest: result()})
				runs = []
				returned = reuse_or_run(
					spec,
					tier,
					reuse_key(),
					store,
					lambda runs=runs: runs.append(1) or result(),
				)
				self.assertEqual(1, len(runs))
				self.assertTrue(returned.fresh)
				self.assertEqual([], store.calls)
				self.assertFalse(reuse_eligible(spec, tier))

	def test_reused_pass_is_marked_not_fresh(self):
		key = reuse_key()
		edit_digest = law_key_digest(law_spec(), Tier.EDIT, key)
		cached = result()
		store = RecordingStore({edit_digest: cached})
		runs = []
		returned = reuse_or_run(
			law_spec(),
			Tier.EDIT,
			key,
			store,
			lambda runs=runs: runs.append(1) or result(),
		)
		self.assertEqual([], runs)
		self.assertFalse(returned.fresh)
		self.assertEqual(cached.outcome, returned.outcome)
		self.assertEqual([("get", edit_digest)], store.calls)

	def test_string_nightly_tier_never_reads_or_writes_store(self):
		key = reuse_key()
		spec = law_spec()
		store = RecordingStore({law_key_digest(spec, Tier.NIGHTLY, key): result()})
		fresh = replace(result(), examples=5)

		self.assertIs(reuse_or_run(spec, "nightly", key, store, lambda: fresh), fresh)
		self.assertEqual(store.calls, [])

	def test_only_non_vacuous_pass_with_full_required_coverage_is_cacheable(self):
		key = reuse_key()
		spec = law_spec(required_classes=frozenset({"required"}))
		digest = law_key_digest(spec, Tier.EDIT, key)
		valid = replace(result(), covered_classes=spec.required_classes)
		invalid_passes = (
			replace(valid, examples=0),
			replace(valid, missing_classes=spec.required_classes),
			replace(valid, covered_classes=frozenset()),
		)
		for invalid in invalid_passes:
			with self.subTest(invalid=invalid):
				store = RecordingStore({digest: invalid})
				self.assertIs(reuse_or_run(spec, Tier.EDIT, key, store, lambda: valid), valid)
				self.assertEqual(store.calls, [("get", digest), ("put", digest, Outcome.PASS)])
				self.assertIs(store.results[digest], valid)

				empty_store = RecordingStore()
				self.assertIs(reuse_or_run(spec, Tier.EDIT, key, empty_store, lambda: invalid), invalid)
				self.assertEqual(empty_store.calls, [("get", digest)])

	def test_non_pass_results_are_never_stored_or_reused(self):
		for outcome in Outcome:
			if outcome is Outcome.PASS:
				continue
			with self.subTest(outcome=outcome):
				key = reuse_key()
				edit_digest = law_key_digest(law_spec(), Tier.EDIT, key)
				store = RecordingStore()
				returned = reuse_or_run(
					law_spec(),
					Tier.EDIT,
					key,
					store,
					lambda outcome=outcome: result(outcome),
				)
				self.assertIs(outcome, returned.outcome)
				self.assertNotIn(("put", edit_digest, outcome), store.calls)

				seeded = RecordingStore({edit_digest: result(outcome)})
				runs = []
				returned = reuse_or_run(
					law_spec(),
					Tier.EDIT,
					key,
					seeded,
					lambda runs=runs, outcome=outcome: runs.append(1) or result(outcome),
				)
				self.assertEqual(1, len(runs))
				self.assertTrue(returned.fresh)
				self.assertEqual([("get", edit_digest)], seeded.calls)

	def test_pass_result_is_stored_under_key_digest(self):
		key = reuse_key()
		store = MemoryStore()
		fresh = result()
		returned = reuse_or_run(law_spec(), Tier.PR, key, store, lambda: fresh)
		self.assertIs(fresh, returned)
		self.assertIs(fresh, store.get(law_key_digest(law_spec(), Tier.PR, key)))

	def test_cached_pass_for_another_law_is_never_reused(self):
		key = reuse_key()
		other = law_spec(id="test.other")
		store = MemoryStore()
		reuse_or_run(other, Tier.EDIT, key, store, lambda: LawResult(law_id="test.other", outcome=Outcome.PASS))
		runs = []
		returned = reuse_or_run(
			law_spec(),
			Tier.EDIT,
			key,
			store,
			lambda: runs.append(1) or result(Outcome.FAIL),
		)
		self.assertEqual([1], runs)
		self.assertIs(Outcome.FAIL, returned.outcome)

	def test_law_key_digest_binds_id_version_namespace_and_tier(self):
		key = reuse_key()
		base = law_key_digest(law_spec(), Tier.EDIT, key)
		variants = (
			law_key_digest(law_spec(id="test.other"), Tier.EDIT, key),
			law_key_digest(law_spec(version=2), Tier.EDIT, key),
			law_key_digest(law_spec(namespace="candidate:pr1"), Tier.EDIT, key),
			law_key_digest(law_spec(), Tier.PR, key),
		)
		for variant in variants:
			self.assertNotEqual(base, variant)

	def test_cached_pass_with_mismatched_law_id_is_a_miss(self):
		key = reuse_key()
		spec = law_spec()
		store = MemoryStore()
		store.put(law_key_digest(spec, Tier.EDIT, key), LawResult(law_id="test.other", outcome=Outcome.PASS))
		runs = []
		reuse_or_run(spec, Tier.EDIT, key, store, lambda: runs.append(1) or result())
		self.assertEqual([1], runs)

	def test_reuse_key_digest_changes_when_any_single_field_changes(self):
		base = reuse_key()
		mutations = {
			"code_tree": "other-tree",
			"tooling_digest": "other-tooling",
			"judge_manifest_digest": "other-manifest",
			"argv": ("python", "tools/verify", "replay"),
			"interpreter": "python-3.12",
			"deps_lock_digest": "other-deps",
			"env": (("CI", "false"),),
			"platform": "linux-x86_64",
			"schema_version": 2,
			"extra_inputs": (("fixture.json", "other-fixture-digest"),),
		}
		self.assertEqual(base.digest, reuse_key().digest)
		for field in fields(ReuseKey):
			with self.subTest(field=field.name):
				self.assertIn(field.name, mutations)
				mutated = replace(base, **{field.name: mutations[field.name]})
				self.assertNotEqual(base.digest, mutated.digest)

	def test_order_by_trace_returns_every_id_affected_first_deterministically(self):
		law_ids = ("alpha", "beta", "gamma", "delta")
		traces = {
			"alpha": frozenset({"tools/unrelated.py"}),
			"beta": frozenset({"tools/changed.py"}),
			"delta": frozenset({"tools/other_changed.py"}),
		}
		changed_paths = {"tools/changed.py", "tools/other_changed.py"}
		ordered = order_by_trace(law_ids, changed_paths, traces)
		self.assertEqual(("beta", "delta", "alpha", "gamma"), ordered)
		self.assertEqual(ordered, order_by_trace(law_ids, changed_paths, traces))
		self.assertCountEqual(law_ids, ordered)
		self.assertEqual(len(law_ids), len(ordered))

	def test_autoloop_cache_adapter_is_documented_stub(self):
		store = AutoloopCacheStore(CheckCache())
		with self.assertRaisesRegex(NotImplementedError, "serialized LawResult JSON"):
			store.get("digest")
		with self.assertRaisesRegex(NotImplementedError, "serialized LawResult JSON"):
			store.put("digest", result())


if __name__ == "__main__":
	unittest.main()
