from __future__ import annotations

import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.cli import main


class MatrixParsingTests(unittest.TestCase):
	def assert_duplicate_rejected(self, candidate_json: str, message: str = "duplicate kill matrix cell") -> None:
		with tempfile.TemporaryDirectory() as directory:
			base = Path(directory) / "base.json"
			candidate = Path(directory) / "candidate.json"
			base.write_text('{"case/law": "survived"}', encoding="utf-8")
			candidate.write_text(candidate_json, encoding="utf-8")
			stderr = io.StringIO()
			with contextlib.redirect_stderr(stderr):
				exit_code = main([
					"weakening", "--base-matrix", str(base), "--cand-matrix", str(candidate), "--strict",
				])

		self.assertEqual(exit_code, 3)
		self.assertIn(f"verify: kernel error: {message}", stderr.getvalue())

	def test_duplicate_list_rows(self):
		self.assert_duplicate_rejected(json.dumps([
			{"case_id": "case", "law_id": "law", "state": "error"},
			{"case_id": "case", "law_id": "law", "state": "killed"},
		]))

	def test_duplicate_mapping_cells_with_different_key_encodings(self):
		self.assert_duplicate_rejected(json.dumps({"case/law": "error", "case\tlaw": "killed"}))

	def test_duplicate_literal_json_keys(self):
		self.assert_duplicate_rejected(
			'{"case/law": "error", "case/law": "killed"}',
			"duplicate kill matrix JSON key",
		)

	def test_duplicate_cells_across_nested_and_flat_mapping_formats(self):
		self.assert_duplicate_rejected(json.dumps({
			"cells": {"case": {"law": "error"}, '["case", "law"]': {"state": "killed"}},
		}))

	def test_duplicate_cells_across_list_row_formats(self):
		self.assert_duplicate_rejected(json.dumps([
			["case", "law", "error"],
			[["case", "law"], "killed"],
		]))

	def test_weakening_exit_codes_with_or_without_strict(self):
		with tempfile.TemporaryDirectory() as directory:
			base = Path(directory) / "base.json"
			candidate = Path(directory) / "candidate.json"
			base.write_text('{"case/law": "killed"}', encoding="utf-8")
			args = ["weakening", "--base-matrix", str(base), "--cand-matrix", str(candidate)]
			for state, expected_exit in (("killed", 0), ("survived", 1), ("error", 3)):
				candidate.write_text(json.dumps({"case/law": state}), encoding="utf-8")
				for flags in ([], ["--strict"]):
					with self.subTest(state=state, flags=flags), contextlib.redirect_stdout(io.StringIO()):
						self.assertEqual(main([*args, *flags]), expected_exit)
