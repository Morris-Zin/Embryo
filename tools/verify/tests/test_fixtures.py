from __future__ import annotations

import json
import sys
import tempfile
import unittest
from decimal import Decimal
from pathlib import Path
from typing import ClassVar

from hypothesis import strategies as st

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.fixtures import (
	Fixture,
	case_id_for,
	diff_fixture_sets,
	load_fixtures,
	save_fixture,
)
from verify.kernel.model import KernelError, LawKind, LawSpec, Outcome, Tier
from verify.kernel.runner import run_law


class FixtureTests(unittest.TestCase):
	def test_order_sensitive_counterexample_stays_failing_after_fixture_replay(self):
		class Adapter:
			def reset(self):
				pass

			def query_key_order(self, filters):
				return tuple(sorted(filters))

		class InputOrderAdapter(Adapter):
			def query_key_order(self, filters):
				return tuple(filters)

		filters = {"warehouse": "A", "company": "B"}

		def law(ctx):
			request = ctx.draw(st.just(filters))
			ctx.check_equal(ctx.world.query_key_order(request), tuple(sorted(request)))

		spec = LawSpec("law.query-key-order", LawKind.INVARIANT, law)
		generated = run_law(spec, InputOrderAdapter, tier=Tier.EDIT, max_examples=1)
		self.assertEqual(generated.outcome, Outcome.FAIL)
		recorded = json.loads(generated.detail)["drawn"]
		with tempfile.TemporaryDirectory() as tmp:
			saved = save_fixture(tmp, spec.id, spec.version, recorded, encoded=True)
			self.assertEqual(saved.case_id, case_id_for(spec.id, [filters]))
			fixtures = load_fixtures(tmp)
			failing = run_law(spec, InputOrderAdapter, tier=Tier.EDIT, max_examples=0, fixtures=fixtures)
			healthy = run_law(spec, Adapter, tier=Tier.EDIT, max_examples=0, fixtures=fixtures)

		self.assertEqual(failing.outcome, Outcome.FAIL)
		self.assertEqual(failing.counterexample, generated.counterexample)
		self.assertEqual(healthy.outcome, Outcome.PASS)
		self.assertNotEqual(saved.case_id, case_id_for(spec.id, [dict(sorted(filters.items()))]))

	def test_case_id_is_stable_and_input_sensitive(self):
		drawn = ({"qty": 2}, [1, 2], "sale")
		first = case_id_for("law.a", drawn)
		self.assertEqual(first, case_id_for("law.a", drawn))
		self.assertTrue(first.startswith("fx-"))
		self.assertEqual(len(first), len("fx-") + 16)
		self.assertNotEqual(first, case_id_for("law.a", ({"qty": 3}, [1, 2], "sale")))
		self.assertNotEqual(first, case_id_for("law.b", drawn))

	def test_save_then_load_round_trip(self):
		with tempfile.TemporaryDirectory() as tmp:
			drawn = ({"qty": 2}, [1, 2], "sale")
			saved = save_fixture(tmp, "law.a", 3, drawn, note="shrunk counterexample")
			loaded = load_fixtures(tmp)
			self.assertEqual(loaded, (saved,))
			self.assertEqual(loaded[0].drawn, drawn)
			self.assertTrue((Path(tmp) / f"{saved.case_id}.json").is_file())

	def test_typed_values_are_saved_in_encoded_form_and_share_case_id(self):
		raw = ({"amount": Decimal("0.005"), "pair": (1, "x")},)
		encoded = (
			{
				"amount": {"__t": "decimal", "value": "0.005"},
				"pair": {"__t": "tuple", "items": [1, "x"]},
			},
		)
		self.assertEqual(case_id_for("law.a", raw), case_id_for("law.a", encoded, encoded=True))
		with tempfile.TemporaryDirectory() as tmp:
			saved = save_fixture(tmp, "law.a", 1, raw)
			self.assertEqual(saved.drawn, encoded)
			loaded = load_fixtures(tmp)
			self.assertEqual(loaded, (saved,))
			self.assertEqual(loaded[0].drawn, encoded)

	def test_append_only_identical_save_is_noop_and_different_content_raises(self):
		with tempfile.TemporaryDirectory() as tmp:
			drawn = (1, "x")
			saved = save_fixture(tmp, "law.a", 1, drawn, note="original")
			again = save_fixture(tmp, "law.a", 1, drawn, note="original")
			self.assertEqual(again, saved)
			self.assertEqual(len(list(Path(tmp).glob("*.json"))), 1)
			with self.assertRaises(KernelError):
				save_fixture(tmp, "law.a", 1, drawn, note="changed")
			with self.assertRaises(KernelError):
				save_fixture(tmp, "law.a", 2, drawn, note="original")

	def test_tampered_case_id_raises(self):
		with tempfile.TemporaryDirectory() as tmp:
			saved = save_fixture(tmp, "law.a", 1, (1,))
			path = Path(tmp) / f"{saved.case_id}.json"
			payload = json.loads(path.read_text(encoding="utf-8"))
			payload["case_id"] = "fx-0000000000000000"
			path.write_text(json.dumps(payload), encoding="utf-8")
			with self.assertRaises(KernelError):
				load_fixtures(tmp)

	def test_bad_schema_raises(self):
		with tempfile.TemporaryDirectory() as tmp:
			path = Path(tmp) / "bad.json"
			path.write_text(
				json.dumps(
					{
						"case_id": "fx-0000000000000000",
						"law_id": "law.a",
						"law_version": "1",
						"drawn": [],
						"note": "",
					}
				),
				encoding="utf-8",
			)
			with self.assertRaises(KernelError):
				load_fixtures(tmp)

	def test_invalid_json_raises(self):
		with tempfile.TemporaryDirectory() as tmp:
			(Path(tmp) / "bad.json").write_text("{not json", encoding="utf-8")
			with self.assertRaises(KernelError):
				load_fixtures(tmp)

	def test_loading_is_sorted_by_case_id(self):
		with tempfile.TemporaryDirectory() as tmp:
			fixtures = [
				save_fixture(tmp, "law.a", 1, (index,), note=str(index))
				for index in range(5)
			]
			loaded = load_fixtures(tmp)
			self.assertEqual([fixture.case_id for fixture in loaded], sorted(fixture.case_id for fixture in fixtures))

	def test_diff_fixture_sets_reports_added_removed_and_modified(self):
		base = (
			Fixture("fx-aaaaaaaaaaaaaaaa", "law.a", 1, (1,)),
			Fixture("fx-bbbbbbbbbbbbbbbb", "law.b", 1, (2,)),
			Fixture("fx-cccccccccccccccc", "law.c", 1, (3,), note="before"),
		)
		candidate = (
			Fixture("fx-aaaaaaaaaaaaaaaa", "law.a", 1, (1,)),
			Fixture("fx-cccccccccccccccc", "law.c", 1, (3,), note="after"),
			Fixture("fx-dddddddddddddddd", "law.d", 1, (4,)),
		)
		self.assertEqual(
			diff_fixture_sets(base, candidate),
			{
				"added": ["fx-dddddddddddddddd"],
				"removed": ["fx-bbbbbbbbbbbbbbbb"],
				"modified": ["fx-cccccccccccccccc"],
			},
		)



class UnregisteredTypeFixtureTests(unittest.TestCase):
	def test_launcher_preflight_accepts_fixtures_whose_pack_types_are_not_registered(self):
		import hashlib
		import json
		import tempfile

		drawn = [{"__t": "dataclass", "type": "some.pack.Unregistered", "fields": {"qty": {"__t": "decimal", "value": "1.5"}}}]
		canonical = json.dumps({"law_id": "pack.law", "drawn": drawn}, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
		case_id = "fx-" + hashlib.sha256(canonical.encode("utf-8")).hexdigest()[:16]
		with tempfile.TemporaryDirectory() as directory:
			payload = {"case_id": case_id, "law_id": "pack.law", "law_version": 1, "drawn": drawn, "note": ""}
			(Path(directory) / f"{case_id}.json").write_text(json.dumps(payload, sort_keys=True, indent=2), encoding="utf-8")
			loaded = load_fixtures(directory, decode_types=False)
			self.assertEqual([fixture.case_id for fixture in loaded], [case_id])
			with self.assertRaises(KernelError):
				load_fixtures(directory)



class WorkerScopedFixtureTests(unittest.TestCase):
	TAGGED: ClassVar = [{"__t": "dataclass", "type": "other.pack.Unregistered", "fields": {"qty": {"__t": "decimal", "value": "2"}}}]

	def test_worker_decodes_only_its_own_laws_fixtures(self):
		import tempfile

		with tempfile.TemporaryDirectory() as directory:
			other = save_fixture(directory, "other.law", 1, self.TAGGED, encoded=True)
			mine = save_fixture(directory, "my.law", 1, (1, "x"))
			loaded = load_fixtures(directory, law_ids={"my.law"})
			self.assertEqual([fixture.case_id for fixture in loaded], [mine.case_id])
			with self.assertRaises(KernelError):
				load_fixtures(directory, law_ids={"other.law"})
			self.assertIn(other.case_id, {fixture.case_id for fixture in load_fixtures(directory, decode_types=False)})

	def test_encoded_save_keeps_tagged_dataclass_draws(self):
		import json
		import tempfile

		with tempfile.TemporaryDirectory() as directory:
			fixture = save_fixture(directory, "other.law", 1, self.TAGGED, encoded=True)
			stored = json.loads((Path(directory) / f"{fixture.case_id}.json").read_text(encoding="utf-8"))
			self.assertEqual(stored["drawn"], self.TAGGED)
			self.assertEqual(save_fixture(directory, "other.law", 1, self.TAGGED, encoded=True), fixture)



class RawTagShapedDrawTests(unittest.TestCase):
	def test_raw_dict_shaped_like_a_tag_stays_a_dict(self):
		import tempfile

		from verify.kernel.codec import decode

		raw = {"__t": "tuple", "items": [1]}
		self.assertNotEqual(case_id_for("law", [raw]), case_id_for("law", [(1,)]))
		with tempfile.TemporaryDirectory() as directory:
			fixture = save_fixture(directory, "law", 1, [raw])
			(loaded,) = load_fixtures(directory)
			self.assertEqual(loaded.case_id, fixture.case_id)
			self.assertEqual(decode(loaded.drawn[0]), raw)


if __name__ == "__main__":
	unittest.main()
