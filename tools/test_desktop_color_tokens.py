from __future__ import annotations

import importlib.util
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
ARCHITECTURE_LINT = REPO_ROOT / "desktop-frontend" / "tools" / "architecture_lint.py"


def load_architecture_lint():
	if not ARCHITECTURE_LINT.exists():
		raise unittest.SkipTest("desktop-frontend is absent")
	spec = importlib.util.spec_from_file_location("desktop_architecture_lint", ARCHITECTURE_LINT)
	module = importlib.util.module_from_spec(spec)
	spec.loader.exec_module(module)
	return module


def scan_files(files: dict[str, str]) -> list[str]:
	module = load_architecture_lint()
	original_root = module.ROOT
	with tempfile.TemporaryDirectory() as directory:
		root = Path(directory)
		ui_dir = root / "crates" / "khitmee-desktop" / "ui"
		ui_dir.mkdir(parents=True)
		for name, source in files.items():
			(ui_dir / name).write_text(source, encoding="utf-8", newline="\n")
		module.ROOT = root
		try:
			return module.lint_design_token_centralization()
		finally:
			module.ROOT = original_root


class DesktopColorTokenTests(unittest.TestCase):
	def test_current_tree_has_no_hard_coded_screen_colours(self):
		module = load_architecture_lint()
		findings = module.lint_design_token_centralization()

		if findings:
			self.fail(
				"hard-coded Slint colour literals found; move each colour into Theme tokens "
				"in ui/theme.slint instead of hard-coding it:\n" + "\n".join(findings)
			)

	def test_screen_file_hex_literal_fails(self):
		findings = scan_files({"screen.slint": "export component Screen inherits Rectangle { background: #123456; }\n"})

		self.assertEqual(len(findings), 1)
		self.assertIn("hard-coded color literal #123456", findings[0])
		self.assertIn("outside centralized design tokens", findings[0])

	def test_theme_file_hex_literal_is_centralized(self):
		findings = scan_files({"theme.slint": "export global Theme { out property <color> ink: #123456; }\n"})

		self.assertEqual(findings, [])

	def test_export_global_hex_literal_is_centralized(self):
		findings = scan_files({
			"screen.slint": "export global ViewTokens {\n    out property <color> ink: #123456;\n}\n"
		})

		self.assertEqual(findings, [])


if __name__ == "__main__":
	unittest.main()
