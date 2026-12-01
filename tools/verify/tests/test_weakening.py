from __future__ import annotations

import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import KernelError, Level
from verify.kernel.weakening import WeakeningReport, append_log, compare, verify_log


def empty_inputs():
	return {}, {}, {}, {}, {}, {}


class CompareTests(unittest.TestCase):
	def test_removed_canary_and_assertion_never_produces_clean_report(self):
		key = ("canary.removed", "law.killer")
		report = compare(
			{key: "killed"},
			{},
			{"law.killer": frozenset({"canary"})},
			{"law.killer": frozenset({"canary"})},
			{"law.killer": Level.TESTED},
			{"law.killer": Level.TESTED},
		)

		self.assertIn(key, report.missing_cells)
		self.assertIn(key, report.lost_kills)
		self.assertFalse(report.is_clean)

	def test_lost_kill_when_candidate_survives(self):
		key = ("case", "law")
		report = compare({key: "killed"}, {key: "survived"}, *empty_inputs()[2:])

		self.assertEqual(report.lost_kills, (key,))
		self.assertEqual(report.missing_cells, ())
		self.assertFalse(report.is_clean)

	def test_non_terminal_candidate_cells_are_reported(self):
		base = {("case", state): "killed" for state in ("error", "skipped", "inconclusive", "timeout", "vacuous")}
		candidate = {key: key[1] for key in base}
		report = compare(base, candidate, *empty_inputs()[2:])

		self.assertEqual(
			report.non_terminal_cells,
			tuple((key[0], key[1], key[1]) for key in sorted(candidate)),
		)
		self.assertFalse(report.is_clean)

	def test_incomplete_states_make_either_side_fail_comparison(self):
		key = ("case", "law")
		completed = {key: "survived"}
		for state in ("missing", "worker_death", "duplicate", "unknown-state"):
			incomplete = {key: state}
			for side, base, candidate in (
				("base", incomplete, completed),
				("candidate", completed, incomplete),
			):
				with self.subTest(side=side, state=state):
					report = compare(base, candidate, *empty_inputs()[2:])

					self.assertEqual(report.non_terminal_cells, (("case", "law", state),))
					self.assertFalse(report.is_clean)

	def test_narrowed_obligations_include_removed_laws(self):
		report = compare(
			{},
			{},
			{
				"law.narrowed": frozenset({"alpha", "beta"}),
				"law.removed": frozenset({"gamma"}),
			},
			{"law.narrowed": frozenset({"alpha", "extra"})},
			{},
			{},
		)

		self.assertEqual(
			report.narrowed_obligations,
			(("law.narrowed", ("beta",)), ("law.removed", ("gamma",))),
		)
		self.assertFalse(report.is_clean)

	def test_level_drops_use_level_rank(self):
		report = compare(
			{},
			{},
			{},
			{},
			{
				"law.drop": Level.TESTED,
				"law.model": Level.MODEL_CHECKED,
				"law.stronger": Level.TESTED,
			},
			{
				"law.drop": Level.OBSERVED,
				"law.model": Level.TESTED,
				"law.stronger": Level.PROVEN_MODEL,
			},
		)

		self.assertEqual(
			report.level_drops,
			(
				("law.drop", Level.TESTED, Level.OBSERVED),
				("law.model", Level.MODEL_CHECKED, Level.TESTED),
			),
		)

	def test_identical_inputs_are_clean(self):
		matrix = {("case", "law"): "killed", ("case", "other-law"): "survived"}
		obligations = {"law": frozenset({"class"})}
		levels = {"law": Level.TESTED}
		report = compare(matrix, dict(matrix), obligations, dict(obligations), levels, dict(levels))

		self.assertTrue(report.is_clean)
		self.assertEqual(report.lost_kills, ())
		self.assertEqual(report.missing_cells, ())

	def test_markdown_and_json_are_deterministic(self):
		key = ("case", "law")
		report = compare({key: "killed"}, {key: "survived"}, *empty_inputs()[2:])

		self.assertEqual(report.to_markdown(), report.to_markdown())
		self.assertEqual(report.to_json(), report.to_json())
		payload = json.loads(report.to_json())
		self.assertEqual(payload["lost_kills"], [{"case_id": "case", "law_id": "law"}])
		self.assertIn("Lost kills", report.to_markdown())


class LogTests(unittest.TestCase):
	def report(self) -> WeakeningReport:
		key = ("case", "law")
		return compare({key: "killed"}, {key: "survived"}, {}, {}, {}, {})

	def test_append_verify_and_digest(self):
		with tempfile.TemporaryDirectory() as directory:
			path = Path(directory) / "weakening.jsonl"
			first = append_log(path, self.report(), reason="first", actor="owner", pr=1)
			second = append_log(path, self.report(), reason="second", actor="owner", pr=1)

			verify_log(path)
			lines = path.read_text(encoding="utf-8").splitlines()
			self.assertEqual(len(lines), 2)
			self.assertEqual(first, hashlib.sha256(lines[0].encode("utf-8")).hexdigest())
			self.assertEqual(second, hashlib.sha256(lines[1].encode("utf-8")).hexdigest())
			self.assertIsNone(json.loads(lines[0])["prev"])
			self.assertEqual(json.loads(lines[1])["prev"], first)

	def test_verify_log_rejects_tampered_middle_line(self):
		with tempfile.TemporaryDirectory() as directory:
			path = Path(directory) / "weakening.jsonl"
			for index in range(3):
				append_log(path, self.report(), reason=f"entry {index}", actor="owner", pr=1)
			lines = path.read_text(encoding="utf-8").splitlines()
			lines[1] = lines[1].replace("entry 1", "entry 9", 1)
			path.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")

			with self.assertRaises(KernelError):
				verify_log(path)

	def test_verify_log_rejects_report_digest_tampering(self):
		with tempfile.TemporaryDirectory() as directory:
			path = Path(directory) / "weakening.jsonl"
			append_log(path, self.report(), reason="first", actor="owner", pr=1)
			line = path.read_text(encoding="utf-8").splitlines()[0]
			line = line.replace('"case_id":"case"', '"case_id":"other"')
			path.write_text(line + "\n", encoding="utf-8", newline="\n")

			with self.assertRaises(KernelError):
				verify_log(path)


if __name__ == "__main__":
	unittest.main()
