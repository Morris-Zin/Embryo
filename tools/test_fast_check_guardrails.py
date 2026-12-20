import contextlib
import fnmatch
import io
import os
import re
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

import fast_check as fc


class TestTimingBudget(unittest.TestCase):
	def test_only_github_actions_gets_the_hosted_budget(self):
		for env, seconds in [
			({}, 60),
			({"CI": "true"}, 60),
			({"GITHUB_ACTIONS": "false"}, 60),
			({"GITHUB_ACTIONS": "true"}, 90),
		]:
			with self.subTest(env=env), mock.patch.dict(os.environ, env, clear=True):
				self.assertEqual(fc.timing_budget_seconds(), seconds)


def write_source(root, rel, source):
	path = root / rel
	path.parent.mkdir(parents=True, exist_ok=True)
	path.write_text(source, encoding="utf-8", newline="\n")
	return path


class TestMonkeyPatchGuardrail(unittest.TestCase):
	def scan(self, source):
		with tempfile.TemporaryDirectory() as directory:
			path = Path(directory) / "sample.py"
			path.write_text(source, encoding="utf-8", newline="\n")
			return fc.scan_monkey_patch_file(path, "sample.py")

	def test_detects_attribute_assignment_on_imported_core_modules_and_symbols(self):
		violations = self.scan(
			"import erpnext\n"
			"import erpnext.accounts.report.gross_profit as gross_profit\n"
			"from frappe.utils import flt\n"
			"erpnext.patched = True\n"
			"gross_profit.execute = lambda: None\n"
			"flt.patched = True\n"
		)

		self.assertEqual(len(violations), 3)
		self.assertTrue(all(violation.rule == "anti-monkey-patch" for violation in violations))
		self.assertIn("erpnext.patched", violations[0].message)

	def test_direct_patch_allowlist_is_exact_path_and_target(self):
		source = (
			"from frappe.model import document\n"
			"document._filter = lambda *a: None\n"
			"document.other = 1\n"
		)
		with mock.patch.dict(fc.MONKEY_PATCH_ALLOWLIST, {"sample.py:document._filter": "x" * 40}):
			violations = self.scan(source)
		self.assertEqual([v.message for v in violations if "document._filter" in v.message], [])
		self.assertTrue(any("document.other" in v.message for v in violations))
		self.assertEqual(len(self.scan(source)), 2)

	def test_detects_augassign_annassign_and_setattr_on_core_symbols(self):
		violations = self.scan(
			"import frappe\n"
			"import erpnext\n"
			"frappe.counter += 1\n"
			"erpnext.answer: int = 42\n"
			"setattr(frappe, 'whitelist', lambda: None)\n"
			"setattr(erpnext.accounts, 'x', 1)\n"
		)

		self.assertEqual(len(violations), 4)
		self.assertTrue(any("setattr" not in violation.message for violation in violations))

	def test_allows_request_local_flags_and_instance_state(self):
		violations = self.scan(
			"import frappe\n"
			"frappe.local.cart = {}\n"
			"frappe.local.cart.items = []\n"
			"frappe.flags.ignore_permissions = True\n"
			"setattr(frappe.local, 'cart', {})\n"
			"setattr(frappe.flags, 'ignore_permissions', True)\n"
			"self.cart = {}\n"
		)

		self.assertEqual(violations, [])

	def test_rejects_replacing_local_container_itself(self):
		violations = self.scan(
			"import frappe\n"
			"frappe.local = {}\n"
			"setattr(frappe, 'local', {})\n"
		)

		self.assertEqual(len(violations), 2)

	def test_production_scan_excludes_tests_and_setup(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			bad = "import frappe\nfrappe.whitelist = lambda: None\n"
			write_source(root, "apps/khitmee_ops/khitmee_ops/tests/test_x.py", bad)
			write_source(root, "apps/khitmee_ops/khitmee_ops/setup/indexes.py", bad)

			self.assertEqual(fc.scan_monkey_patches(root), [])

	def test_detects_setattr_and_assignment_after_dynamic_core_import(self):
		violations = self.scan(
			"import importlib\n"
			"module_name = 'erpnext.stock.stock_ledger'\n"
			"mod = importlib.import_module(module_name)\n"
			"setattr(mod, 'update_qty_in_future_sle', lambda: None)\n"
			"mod.other_patch = True\n"
		)

		self.assertEqual(len(violations), 2)
		self.assertTrue(all("dynamically imported" in violation.message for violation in violations))
		self.assertIn("erpnext.stock.stock_ledger.update_qty_in_future_sle", violations[0].message)

	def test_detects_frappe_get_attr_and_import_helper_core_objects(self):
		violations = self.scan(
			"import importlib\n"
			"import frappe\n"
			"def load(name):\n"
			"    return importlib.import_module(name)\n"
			"first = load('erpnext.stock.stock_ledger')\n"
			"first.x = 1\n"
			"second = frappe.get_attr('erpnext.stock.utils')\n"
			"setattr(second, 'x', 1)\n"
		)

		self.assertEqual(len(violations), 2)

	def test_dynamic_import_of_noncore_module_is_not_a_monkey_patch(self):
		violations = self.scan(
			"import importlib\n"
			"mod = importlib.import_module('khitmee_ops.api.search')\n"
			"setattr(mod, 'x', 1)\n"
		)

		self.assertEqual(violations, [])

	def test_sanctioned_dynamic_patches_are_explicitly_allowlisted_with_justifications(self):
		self.assertGreaterEqual(len(fc.MONKEY_PATCH_ALLOWLIST), 16)
		# Sanctioned patches may live only in the two reviewed dispatcher modules.
		sanctioned_paths = {fc.VOUCHER_FASTPATH_PATH, fc.INVOICE_SERIES_PATH}
		for key in fc.MONKEY_PATCH_ALLOWLIST:
			path, _, target = key.partition(":")
			self.assertIn(path, sanctioned_paths, key)
			self.assertTrue(target, key)
		self.assertTrue(all(isinstance(reason, str) and len(reason) > 30 for reason in fc.MONKEY_PATCH_ALLOWLIST.values()))

		root = TOOLS_DIR.parent
		path = root / fc.VOUCHER_FASTPATH_PATH
		self.assertEqual(fc.scan_monkey_patch_file(path, fc.VOUCHER_FASTPATH_PATH), [])


class TestCoreAndHooksGuardrails(unittest.TestCase):
	def test_core_file_edit_detection_scoped_to_root_core_packages(self):
		violations = fc.core_change_violations([
			"erpnext/accounts/report/gross_profit/gross_profit.py",
			"frappe/model/document.py",
			"frappe-config/compose.yaml",
			"apps/khitmee_ops/khitmee_ops/hooks.py",
		])

		self.assertEqual([violation.path for violation in violations], [
			"erpnext/accounts/report/gross_profit/gross_profit.py",
			"frappe/model/document.py",
		])

	def scan_hooks(self, source):
		with tempfile.TemporaryDirectory() as directory:
			path = Path(directory) / "hooks.py"
			path.write_text(source, encoding="utf-8", newline="\n")
			return fc.scan_hooks_overrides_file(path, "hooks.py")

	def test_hooks_override_detection_rejects_unallowlisted_entries(self):
		violations = self.scan_hooks(
			"override_doctype_class = {'Sales Invoice': 'x.Custom'}\n"
			"override_whitelisted_methods = {'frappe.core.x': 'x.y'}\n"
		)

		self.assertEqual(len(violations), 2)
		self.assertTrue(all(violation.rule == "hooks-overrides" for violation in violations))

	def test_hooks_override_detection_accepts_empty_static_dicts(self):
		self.assertEqual(self.scan_hooks("override_doctype_class = {}\n"), [])

	def test_hooks_override_detection_fails_closed_for_nonstatic_values(self):
		violations = self.scan_hooks("import x\noverride_doctype_class = x.OVERRIDES\n")

		self.assertEqual(len(violations), 1)
		self.assertIn("statically inspectable", violations[0].message)


class TestPackageBoundaryGuardrail(unittest.TestCase):
	def test_summary_table_boundary_bypass_detection_and_query_hint(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			term = fc.SUMMARY_DOCTYPES[0]
			table_term = "tab" + term
			write_source(
				root,
				"apps/khitmee_ops/khitmee_ops/api/bad.py",
				"doctype = " + repr(term) + "\n"
				"sql = " + repr("SELECT x FROM " + table_term) + "\n",
			)

			violations = fc.scan_package_boundaries(root)

		self.assertGreaterEqual(len(violations), 2)
		self.assertTrue(all(violation.rule == "package-boundary" for violation in violations))
		self.assertTrue(any(fc.QUERY_PROFIT_HINT in violation.message for violation in violations))

	def test_summary_boundary_allows_store_doctype_setup_and_tests(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			term = fc.SUMMARY_DOCTYPES[1]
			source = "name = " + repr(term) + "\n"
			for rel in (
				"apps/khitmee_ops/khitmee_ops/profit_summary/store.py",
				"apps/khitmee_ops/khitmee_ops/khitmee_ops/doctype/example/example.py",
				"apps/khitmee_ops/khitmee_ops/setup/indexes.py",
				"apps/khitmee_ops/khitmee_ops/tests/test_example.py",
			):
				write_source(root, rel, source)

			self.assertEqual(fc.scan_package_boundaries(root), [])

	def test_export_log_boundary_has_separate_service_and_api_allowlist(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			term = fc.EXPORT_LOG_DOCTYPE
			source = "name = " + repr(term) + "\n"
			write_source(root, "apps/khitmee_ops/khitmee_ops/api/other.py", source)

			violations = fc.scan_package_boundaries(root)
			self.assertEqual(len(violations), 1)
			self.assertIn("export service boundary", violations[0].message)

		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			for rel in (
				"apps/khitmee_ops/khitmee_ops/profit_summary/export_service.py",
				"apps/khitmee_ops/khitmee_ops/api/profit_export.py",
			):
				write_source(root, rel, source)
			write_source(root, "apps/khitmee_ops/khitmee_ops/profit_summary/store.py", source)

			violations = fc.scan_package_boundaries(root)
			self.assertEqual(len(violations), 1)
			self.assertIn("profit_summary/store.py", violations[0].path)


class TestVerifyKernelImportBoundaryGuardrail(unittest.TestCase):
	def test_kernel_module_importing_forbidden_modules_is_rejected(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_source(
				root,
				"tools/verify/kernel/bad.py",
				"import frappe\n"
				"from erpnext.stock import stock_ledger\n"
				"import khitmee_ops.api\n"
				"from autoloop import guard\n"
				"import tools.autoloop.guard\n"
				"from tools import autoloop\n"
				"import importlib\n"
				"MODULE = 'frappe.utils'\n"
				"importlib.import_module(MODULE)\n",
			)

			violations = fc.scan_verify_kernel_import_boundaries(root)

		self.assertEqual(len(violations), 7)
		self.assertTrue(all(violation.rule == "kernel-import-boundary" for violation in violations))
		self.assertEqual(violations[0].path, "tools/verify/kernel/bad.py")
		for module in ("frappe", "erpnext.stock", "khitmee_ops.api", "autoloop", "tools.autoloop", "frappe.utils"):
			self.assertTrue(any(repr(module) in violation.message for violation in violations), module)
		self.assertTrue(any("dynamically imports" in violation.message for violation in violations))

	def test_clean_kernel_module_and_pack_imports_are_allowed(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_source(
				root,
				"tools/verify/kernel/clean.py",
				"import importlib\n"
				"import json\n"
				"from verify.kernel.model import LawSpec\n"
				"MODULE = 'verify.kernel.model'\n"
				"importlib.import_module(MODULE)\n",
			)
			write_source(root, "tools/verify/packs/erpnext/pack.py", "import frappe\n")

			self.assertEqual(fc.scan_verify_kernel_import_boundaries(root), [])


class TestSqlFootgunGuardrail(unittest.TestCase):
	def scan(self, source, display_path="apps/khitmee_ops/khitmee_ops/api/example.py"):
		with tempfile.TemporaryDirectory() as directory:
			path = Path(directory) / "example.py"
			path.write_text(source, encoding="utf-8", newline="\n")
			return fc.scan_sql_footguns_file(path, display_path)

	def test_select_star_is_rejected_but_select_one_and_count_star_are_allowed(self):
		violations = self.scan("bad = 'SELECT * FROM `tabX`'\n")
		self.assertEqual(len(violations), 1)
		self.assertIn("SELECT * FROM", violations[0].message)

		allowed = self.scan(
			"one = 'SELECT 1 FROM `tabX` LIMIT 1'\n"
			"count = 'SELECT COUNT(*) FROM `tabX`'\n"
		)
		self.assertEqual(allowed, [])

	def test_unbatched_fstring_dynamic_in_is_rejected(self):
		violations = self.scan(
			"def query(ids):\n"
			"    placeholders = ', '.join(['%s'] * len(ids))\n"
			"    return f'SELECT x FROM t WHERE id IN ({placeholders})'\n"
		)

		self.assertEqual(len(violations), 1)
		self.assertIn("dynamic IN placeholders", violations[0].message)

	def test_unbatched_format_dynamic_in_is_rejected(self):
		violations = self.scan(
			"def query(ids):\n"
			"    placeholders = ', '.join(['%s'] * len(ids))\n"
			"    return 'SELECT x FROM t WHERE id IN ({placeholders})'.format(placeholders=placeholders)\n"
		)

		self.assertEqual(len(violations), 1)

	def test_batched_dynamic_in_and_static_in_are_allowed(self):
		violations = self.scan(
			"def query(ids):\n"
			"    rows = []\n"
			"    for chunk in batched(ids, 100):\n"
			"        placeholders = ', '.join(['%s'] * len(chunk))\n"
			"        rows.append(f'SELECT x FROM t WHERE id IN ({placeholders})')\n"
			"    static = \"SELECT x FROM t WHERE status IN ('a', 'b')\"\n"
			"    return rows, static\n"
		)

		self.assertEqual(violations, [])

	def test_documented_transitional_allowlist_entry_is_accepted(self):
		violations = self.scan(
			"def _fetch_rates_and_quantities(rows):\n"
			"    placeholders = ', '.join(['%s'] * len(rows))\n"
			"    return f'SELECT x FROM t WHERE id IN ({placeholders})'\n",
			fc.SEARCH_PATH,
		)

		self.assertEqual(violations, [])


class TestOracleRegistryGuardrail(unittest.TestCase):
	def test_unregistered_report_module_fails_oracle_registry(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_source(
				root,
				"apps/khitmee_ops/khitmee_ops/khitmee_ops/report/new_report/new_report.py",
				"def execute(filters=None):\n    return [], []\n",
			)

			violations = fc.scan_oracle_registry(root)

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "oracle-registry")
		self.assertIn("ORACLE_REGISTRY", violations[0].message)

	def test_no_oracle_reason_near_top_is_accepted(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_source(
				root,
				"apps/khitmee_ops/khitmee_ops/khitmee_ops/report/new_report/new_report.py",
				"# no-oracle-reason: pure presentation adapter with no financial calculation\n"
				"def execute(filters=None):\n    return [], []\n",
			)

			self.assertEqual(fc.scan_oracle_registry(root), [])

	def test_registered_module_requires_existing_parity_test(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_source(
				root,
				"apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py",
				"def execute(filters=None):\n    return [], []\n",
			)

			violations = fc.scan_oracle_registry(root)

		self.assertEqual(len(violations), 1)
		self.assertIn("does not exist", violations[0].message)

	def test_profit_summary_modules_are_discovered_when_present(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_source(
				root,
				"apps/khitmee_ops/khitmee_ops/profit_summary/query.py",
				"def query_profit(filters):\n    return {}\n",
			)

			violations = fc.scan_oracle_registry(root)

		self.assertEqual(len(violations), 1)
		self.assertIn("profit_summary/query.py", violations[0].path)


class TestRustLfLineEndings(unittest.TestCase):
	def scan_files(self, files):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			for rel, data in files.items():
				path = root / rel
				path.parent.mkdir(parents=True, exist_ok=True)
				path.write_bytes(data)
			return fc.scan_rust_lf_line_endings(root, sorted(files))

	def test_crlf_rust_file_is_rejected(self):
		violations = self.scan_files({"src/crlf.rs": b"fn first() {}\r\nfn second() {}\r\n"})

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "rust-lf-line-endings")
		self.assertEqual(violations[0].path, "src/crlf.rs")
		self.assertEqual(violations[0].line, 1)
		self.assertIn("convert the file to LF", violations[0].message)
		self.assertIn("*.rs is pinned to LF in .gitattributes", violations[0].message)

	def test_mixed_line_endings_are_rejected_at_the_first_cr_line(self):
		violations = self.scan_files({"src/mixed.rs": b"fn first() {}\nfn second() {}\r\n"})

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "rust-lf-line-endings")
		self.assertEqual(violations[0].line, 2)

	def test_lf_rust_file_is_accepted(self):
		self.assertEqual(self.scan_files({"src/clean.rs": b"fn first() {}\nfn second() {}\n"}), [])

	def test_non_rust_files_are_ignored(self):
		self.assertEqual(self.scan_files({"src/interface.slint": b"export component X {}\r\n"}), [])

	def test_current_tree_has_no_cr_bytes_in_tracked_rust_sources(self):
		self.assertEqual(fc.scan_rust_lf_line_endings(TOOLS_DIR.parent), [])


class TestDesktopStarterRowBoundary(unittest.TestCase):
	CURRENT_HELPER = (
		"pub(super) fn remove_untouched_starter_row(doc: &mut Value, key: &str, child: &Value) {\n"
		"    let Some([row]) = doc[key].as_array().map(Vec::as_slice) else {\n"
		"        return;\n"
		"    };\n"
		"    if !value_is_truthy(row.get(\"__islocal\")) {\n"
		"        return;\n"
		"    }\n"
		"    let mut checked = frappe_fields(child)\n"
		"        .iter()\n"
		"        .filter(|field| {\n"
		"            value_is_truthy(field.get(\"reqd\"))\n"
		"                || (value_is_truthy(field.get(\"in_list_view\"))\n"
		"                    && !value_is_truthy(field.get(\"read_only\")))\n"
		"        })\n"
		"        .filter_map(|field| Some((field[\"fieldname\"].as_str()?, field)))\n"
		"        .peekable();\n"
		"    // A starter row can contain required defaults such as a conversion factor.\n"
		"    if checked.peek().is_some()\n"
		"        && checked.all(|(name, field)| {\n"
		"            !crate::frappe_core::list::frappe_js_truthy(&row[name])\n"
		"                || default_value_for_field(field).as_ref() == row.get(name)\n"
		"        })\n"
		"    {\n"
		"        delete_child_row(doc, key, 0);\n"
		"    }\n"
		"}\n"
	)

	def test_copy_of_current_helper_body_is_rejected_outside_the_canonical_function(self):
		source = self.CURRENT_HELPER.replace(
			"fn remove_untouched_starter_row",
			"fn cleanup_starter",
			1,
		)

		violations = fc.scan_desktop_starter_row_source(
			source,
			"desktop-frontend/crates/khitmee-desktop/src/frappe_core/integration/page_head.rs",
		)

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "desktop-starter-row-boundary")
		self.assertIn("desk_writes::remove_untouched_starter_row", violations[0].message)

	def test_current_canonical_helper_body_is_allowed(self):
		self.assertEqual(
			fc.scan_desktop_starter_row_source(self.CURRENT_HELPER, fc.DESKTOP_STARTER_ROW_HELPER_PATH),
			[],
		)

	def test_cfg_test_item_before_helper_copy_does_not_hide_production_code(self):
		helper_copy = self.CURRENT_HELPER.replace(
			"fn remove_untouched_starter_row",
			"fn cleanup_starter",
			1,
		)
		source = (
			"#[cfg(test)]\n"
			"thread_local! {\n"
			"    static BINDINGS: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };\n"
			"}\n"
			"\n"
			+ helper_copy
			+ "\n"
			"fn main() -> Result<(), slint::PlatformError> {\n"
			"    #[cfg(test)]\n"
			"    let test_only = install_bindings();\n"
			"    run_app();\n"
			"    Ok(())\n"
			"}\n"
			"\n"
			"#[cfg(test)]\n"
			"mod bindings_tests {\n"
			"    #[test]\n"
			"    fn fixture() {\n"
			"        value_is_truthy(row.get(\"__islocal\"));\n"
			"    }\n"
			"}\n"
		)

		violations = fc.scan_desktop_starter_row_source(
			source,
			"desktop-frontend/crates/khitmee-desktop/src/main.rs",
		)

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "desktop-starter-row-boundary")
		self.assertIn("desk_writes::remove_untouched_starter_row", violations[0].message)

	def test_cfg_not_test_items_remain_in_scope(self):
		source = (
			"#[cfg(not(test))]\n"
			"fn cleanup_starter(doc: &mut Value, key: &str, child: &Value) {\n"
			"    if value_is_truthy(row.get(\"__islocal\")) && checked.iter().all(|field| !frappe_js_truthy(row.get(*field))) {\n"
			"        delete_child_row(doc, key, 0);\n"
			"    }\n"
			"}\n"
		)

		violations = fc.scan_desktop_starter_row_source(source, "example.rs")

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "desktop-starter-row-boundary")

	def test_cfg_test_exclusion_preserves_later_line_numbers(self):
		helper_copy = self.CURRENT_HELPER.replace(
			"fn remove_untouched_starter_row",
			"fn cleanup_starter",
			1,
		)
		prefix = "#[cfg(test)]\nmod early_tests {\n    fn fixture() {}\n}\n\n"
		helper_start_line = prefix.count("\n") + 1
		source = prefix + helper_copy

		violations = fc.scan_desktop_starter_row_source(source, "example.rs")

		self.assertEqual(len(violations), 1)
		islocal_line = helper_start_line + next(
			index
			for index, line in enumerate(helper_copy.splitlines())
			if "value_is_truthy(row.get(\"__islocal\"))" in line
		)
		self.assertEqual(violations[0].line, islocal_line)

	def test_inline_starter_row_classification_from_past_bulk_add_mistake_is_rejected(self):
		historical_sources = [
			"let untouched: Vec<usize> = draft[key.as_str()].as_array().into_iter().flatten().enumerate()\n"
			"    .filter(|(_, row)| value_is_truthy(row.get(\"__islocal\")) && !required.is_empty()\n"
			"        && required.iter().all(|field| !js_truthy(row.get(*field))))\n"
			"    .map(|(index, _)| index)\n"
			"    .collect();\n",
			"let starter_untouched = match draft[key.as_str()].as_array().map(Vec::as_slice) {\n"
			"    Some([row]) => value_is_truthy(row.get(\"__islocal\")) && !checked.is_empty()\n"
			"        && checked.iter().all(|field| !js_truthy(row.get(*field))),\n"
			"    _ => false,\n"
			"};\n",
		]

		for source in historical_sources:
			with self.subTest(source=source):
				violations = fc.scan_desktop_starter_row_source(
					source,
					"desktop-frontend/crates/khitmee-desktop/src/frappe_core/integration/page_head.rs",
				)

				self.assertEqual(len(violations), 1)
				self.assertEqual(violations[0].rule, "desktop-starter-row-boundary")
				self.assertIn("desk_writes::remove_untouched_starter_row", violations[0].message)

	def test_canonical_helper_is_the_only_allowed_manual_classification(self):
		source = (
			"pub(super) fn remove_untouched_starter_row(doc: &mut Value, key: &str, child: &Value) {\n"
			"    let starter_untouched = match doc[key].as_array().map(Vec::as_slice) {\n"
			"        Some([row]) => value_is_truthy(row.get(\"__islocal\"))\n"
			"            && checked.iter().all(|field| !frappe_js_truthy(row.get(*field))),\n"
			"        _ => false,\n"
			"    };\n"
			"    if starter_untouched {\n"
			"        delete_child_row(doc, key, 0);\n"
			"    }\n"
			"}\n"
		)

		self.assertEqual(
			fc.scan_desktop_starter_row_source(source, fc.DESKTOP_STARTER_ROW_HELPER_PATH),
			[],
		)

	def test_test_modules_and_ordinary_row_deletion_are_not_starter_classification(self):
		source = (
			"fn delete_selected() {\n"
			"    delete_child_row(doc, key.as_str(), index);\n"
			"    for key in [\"__islocal\", \"__onload\"] {}\n"
			"}\n"
			"#[cfg(test)]\n"
			"mod tests {\n"
			"    fn fixture() {\n"
			"        value_is_truthy(row.get(\"__islocal\"));\n"
			"    }\n"
			"}\n"
		)

		self.assertEqual(fc.scan_desktop_starter_row_source(source, "example.rs"), [])

	def test_current_desktop_tree_has_no_inline_starter_row_classification(self):
		self.assertEqual(fc.scan_desktop_starter_row_boundary(TOOLS_DIR.parent), [])


class TestDesktopLintBlanket(unittest.TestCase):
	def scan(self, source):
		return fc.scan_desktop_lint_blanket_source(source, "example.rs")

	def test_inner_blanket_is_rejected(self):
		violations = self.scan("#![allow(unused_imports, dead_code)]\n")

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "desktop-lint-blanket")
		self.assertEqual(violations[0].line, 1)
		self.assertIn("#[cfg(test)]", violations[0].message)

	def test_item_level_allow_is_rejected(self):
		violations = self.scan("#[allow(dead_code)]\nfn helper() {}\n")

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "desktop-lint-blanket")

	def test_cfg_attr_allow_is_rejected(self):
		violations = self.scan("#![cfg_attr(not(windows), allow(dead_code))]\n")

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "desktop-lint-blanket")

	def test_inner_expect_is_rejected(self):
		violations = self.scan("#![expect(unused_imports, reason = \"pending cleanup\")]\n")

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "desktop-lint-blanket")

	def test_item_level_expect_is_rejected(self):
		violations = self.scan("#[expect(dead_code, reason = \"pending cleanup\")]\nfn helper() {}\n")

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "desktop-lint-blanket")

	def test_cfg_attr_expect_is_rejected(self):
		violations = self.scan("#![cfg_attr(not(windows), expect(dead_code, reason = \"platform helper\"))]\n")

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].rule, "desktop-lint-blanket")

	def test_multiline_cfg_attr_expect_is_rejected(self):
		violations = self.scan("#![cfg_attr(\n    not(windows),\n    expect(unused_imports, reason = \"platform helper\"),\n)]\n")

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].line, 1)

	def test_unrelated_allow_is_accepted(self):
		self.assertEqual(self.scan("#[allow(clippy::too_many_arguments)]\nfn helper() {}\n"), [])

	def test_clean_file_and_string_literal_are_accepted(self):
		source = (
			"fn helper() {\n"
			"    let text = \"#[allow(dead_code)]\";\n"
			"}\n"
		)

		self.assertEqual(self.scan(source), [])

	def test_multiline_blanket_is_rejected(self):
		violations = self.scan("#![allow(\n    unused_imports,\n    dead_code,\n)]\n")

		self.assertEqual(len(violations), 1)
		self.assertEqual(violations[0].line, 1)

	def test_current_desktop_tree_is_clean(self):
		self.assertEqual(fc.scan_desktop_lint_blankets(TOOLS_DIR.parent), [])


class TestDevToolGate(unittest.TestCase):
	def test_missing_dev_tools_are_reported_together(self):
		def failing_runner(*args, **kwargs):
			raise FileNotFoundError

		missing = fc.missing_dev_tools(
			which=lambda name: None,
			find_spec=lambda name: None,
			runner=failing_runner,
			script_finder=lambda name, which=None: None,
		)

		self.assertEqual(missing, ["ruff", "hypothesis", "unittest-parallel", "zizmor"])

	def test_missing_dev_tool_diagnostic_contains_exact_bootstrap_command(self):
		with mock.patch.object(fc, "missing_dev_tools", return_value=["ruff", "hypothesis", "unittest-parallel", "zizmor"]):
			with self.assertRaises(RuntimeError) as raised:
				fc.assert_dev_tools_available()

		self.assertIn("ruff", str(raised.exception))
		self.assertIn("hypothesis", str(raised.exception))
		self.assertIn("unittest-parallel", str(raised.exception))
		self.assertIn("zizmor", str(raised.exception))
		self.assertIn(fc.DEV_BOOTSTRAP_COMMAND, str(raised.exception))
		self.assertIn("bootstrap with exactly:", str(raised.exception))

	def test_python_module_ruff_counts_as_available(self):
		class Result:
			returncode = 0

		missing = fc.missing_dev_tools(
			which=lambda name: None,
			find_spec=lambda name: object(),
			runner=lambda *args, **kwargs: Result(),
			script_finder=lambda name, which=None: "/venv/bin/zizmor",
		)

		self.assertEqual(missing, [])


class TestZizmorGate(unittest.TestCase):
	def test_zizmor_gate_is_explicitly_offline(self):
		with (
			mock.patch.object(fc, "assert_dev_tools_available"),
			mock.patch.object(fc, "installed_script", return_value="/venv/bin/zizmor"),
			mock.patch.object(fc, "run", return_value="") as run_mock,
		):
			fc.zizmor_workflows(Path("/repo"))

		argv = run_mock.call_args.args[0]
		self.assertEqual(argv[0], "/venv/bin/zizmor")
		self.assertIn("--offline", argv)
		self.assertIn("--collect=workflows", argv)


class TestParallelUnittestSelection(unittest.TestCase):
	def test_tools_suite_uses_measured_test_parallelism(self):
		with mock.patch.object(fc.os, "cpu_count", return_value=32):
			command = fc.unittest_parallel_command(Path("/repo"))

		self.assertIn("--level", command)
		self.assertEqual(command[command.index("--level") + 1], "test")
		self.assertEqual(command[command.index("-j") + 1], "16" if os.name == "nt" else "12")
		self.assertEqual(command[command.index("-s") + 1], "/repo/tools")

	def test_shared_tools_suite_selects_unit_tests_and_leaves_dedicated_ci_suites_out(self):
		command = fc.unittest_parallel_command(TOOLS_DIR.parent)
		patterns = [command[index + 1] for index, arg in enumerate(command[:-1]) if arg == "-k"]

		for test_id in (
			"test_fast_check_guardrails.TestZizmorGate.test_zizmor_gate_is_explicitly_offline",
			"autoloop.test_autoloop.TestReport.test_report",
			"autoloop.admission.test_admission.AdmissionTests.test_each_cap_and_bounds_are_independently_required",
		):
			with self.subTest(test_id=test_id):
				self.assertTrue(any(fnmatch.fnmatchcase(test_id, pattern) for pattern in patterns))

		for test_id in (
			"verify.tests.test_model.ModelTests.test_level_rank_orders_strongest_first",
			"autoloop.integration_tests.test_integration.IntegrationTests.test_check_reports_added_skip_against_frozen_base",
			"autoloop.integration_tests.test_stack_incidents.StackAcceptanceTests.test_declared_stack_passes_after_refresh_with_both_checkpoints_intact",
		):
			with self.subTest(test_id=test_id):
				self.assertFalse(any(fnmatch.fnmatchcase(test_id, pattern) for pattern in patterns))

	def test_verify_suite_has_own_unfiltered_command_and_timeout(self):
		self.assertEqual(fc.VERIFY_FAST_SUITE, "tools/verify/tests")
		command = fc.unittest_parallel_command(TOOLS_DIR.parent, fc.VERIFY_FAST_SUITE)

		self.assertEqual(command[command.index("-s") + 1], (TOOLS_DIR.parent / "tools/verify/tests").as_posix())
		self.assertEqual(command[command.index("-t") + 1], (TOOLS_DIR.parent / "tools").as_posix())
		self.assertNotIn("-k", command)
		self.assertEqual(fc.TOOLS_VERIFY_TEST_TIMEOUT, 60)

	def test_kernel_self_check_overlaps_only_on_wide_hosts(self):
		for cpus, expected in ((14, True), (4, False)):
			with self.subTest(cpus=cpus):
				intervals = self._run_fake_python_suites(cpus)
				self.assertEqual(self._overlaps(intervals["parallel:tools"], intervals["kernel"]), expected)

	def _run_fake_python_suites(self, cpus):
		intervals = {}

		def fake_parallel_command(root, suite="tools", *, wsl=None):
			return [f"parallel:{suite}"]

		def fake_discovery(root, suite):
			return [f"serial:{suite}"], root

		def fake_run(argv, cwd, timeout=45, **env):
			key = argv[0]
			start = time.monotonic()
			time.sleep(0.02)
			intervals[key] = (start, time.monotonic())
			return "Ran 1 test\n"

		with (
			mock.patch.object(fc, "wsl_tools_runtime", return_value=fc.WslToolsRuntime("/python", cpus)),
			mock.patch.object(fc, "unittest_parallel_command", side_effect=fake_parallel_command),
			mock.patch.object(fc, "unittest_discovery_invocation", side_effect=fake_discovery),
			mock.patch.object(fc, "windows_tools_test_command", return_value=["serial:windows"]),
			mock.patch.object(fc, "verify_kernel_self_check_command", return_value=["kernel"]),
			mock.patch.object(fc, "run", side_effect=fake_run),
		):
			fc.run_python_tests(Path("/repo"))
		return intervals

	@staticmethod
	def _overlaps(first, second):
		return first[0] < second[1] and second[0] < first[1]

	def test_windows_paths_normalize_to_posix_for_unittest_and_git(self):
		from pathlib import PureWindowsPath

		win_root = PureWindowsPath(r"C:\work\Khitmee-ERPNext")
		self.assertEqual(fc._git_safe_dir(win_root), "C:/work/Khitmee-ERPNext")
		command = fc.unittest_parallel_command(Path("C:/work/Khitmee-ERPNext"))
		self.assertEqual(command[command.index("-s") + 1], "C:/work/Khitmee-ERPNext/tools")

	def test_windows_tools_suite_uses_wsl_python_and_keeps_discovery_patterns(self):
		root = Path("E:/work with spaces/Khitmee-ERPNext")
		wsl = fc.WslToolsRuntime("/home/dev/.cache/venv/bin/python", 4)
		with mock.patch.object(fc, "unittest_parallel_include_patterns", return_value=["test_*", "autoloop.test_*"]):
			argv = fc.unittest_parallel_command(root, wsl=wsl)
			self.assertEqual(argv[argv.index(wsl.python) + 1:], [
				"-B", "-m", "unittest_parallel", "-s", "/mnt/e/work with spaces/Khitmee-ERPNext/tools",
				"-p", "test_*.py", "--level", "test", "-j", "4", "-q", "-k", "test_*", "-k", "autoloop.test_*",
			])
		self.assertEqual(argv[:6], ["wsl.exe", "-d", "KhitmeeERPNext", "--cd", "/mnt/e/work with spaces/Khitmee-ERPNext", "--"])
		self.assertIn("GIT_CONFIG_VALUE_0=/mnt/e/work with spaces/Khitmee-ERPNext", argv)

	def test_tools_suite_keeps_native_python_without_the_wsl_distro(self):
		root = Path("E:/work/Khitmee-ERPNext")
		probe = mock.Mock(return_value=mock.Mock(returncode=1))
		with mock.patch.object(fc, "run") as setup:
			runtime = fc.wsl_tools_runtime(root, os_name="nt", which=lambda binary: binary, runner=probe)
		setup.assert_not_called()
		self.assertIsNone(runtime)
		self.assertEqual(fc.unittest_parallel_command(root, wsl=runtime)[0], sys.executable)

	def test_unprovisioned_wsl_environment_keeps_the_native_offline_tools_suite(self):
		root = Path("E:/work/Khitmee-ERPNext")
		probe = mock.Mock(return_value=mock.Mock(returncode=0))
		with (
			mock.patch.object(fc, "windows_path_to_wsl", return_value="/mnt/e/work"),
			mock.patch.object(fc, "run", return_value="null\n") as setup,
			contextlib.redirect_stderr(io.StringIO()) as stderr,
		):
			runtime = fc.wsl_tools_runtime(root, os_name="nt", which=lambda binary: binary, runner=probe)
		self.assertIsNone(runtime)
		self.assertIn("--check-only", setup.call_args.args[0])
		self.assertIn("fast-check-wsl-setup", stderr.getvalue())
		self.assertEqual(fc.unittest_parallel_command(root, wsl=runtime)[0], sys.executable)

	def test_explicit_wsl_setup_is_the_only_provisioning_path(self):
		root = Path("E:/work/Khitmee-ERPNext")
		probe = mock.Mock(return_value=mock.Mock(returncode=0))
		with (
			mock.patch.object(fc, "windows_path_to_wsl", return_value="/mnt/e/work"),
			mock.patch.object(fc, "run", return_value='["/home/dev/.cache/venv/bin/python", 8]\n') as setup,
		):
			runtime = fc.wsl_tools_runtime(root, os_name="nt", which=lambda binary: binary, runner=probe, provision=True)
		self.assertNotIn("--check-only", setup.call_args.args[0])
		self.assertEqual(runtime.cpus, 8)

	def test_tools_suite_surfaces_wsl_dependency_setup_errors(self):
		root = Path("E:/work/Khitmee-ERPNext")
		probe = mock.Mock(return_value=mock.Mock(returncode=0))
		with (
			mock.patch.object(fc, "windows_path_to_wsl", return_value="/mnt/e/work"),
			mock.patch.object(fc, "run", side_effect=RuntimeError("missing dependency")),
		):
			with self.assertRaisesRegex(RuntimeError, "KhitmeeERPNext WSL dev environment setup failed.*missing dependency"):
				fc.wsl_tools_runtime(root, os_name="nt", which=lambda binary: binary, runner=probe)

	def test_windows_linked_worktree_routes_git_metadata_with_the_tools_command(self):
		with tempfile.TemporaryDirectory() as tmp:
			root = Path(tmp)
			(root / ".git").write_text("gitdir: E:/repo/.git/worktrees/example\n", encoding="utf-8")
			with (
				mock.patch.object(fc, "windows_path_to_wsl", side_effect=[
					"/mnt/c/worktree", "/mnt/c/tools/fast_check_wsl.py", "/mnt/e/repo/.git/worktrees/example", "/mnt/c/worktree",
				]),
				mock.patch.object(fc, "run", return_value='setup output\n["/home/dev/.cache/venv/bin/python", 24]\n'),
			):
				probe = mock.Mock(return_value=mock.Mock(returncode=0))
				wsl = fc.wsl_tools_runtime(root, os_name="nt", which=lambda binary: binary, runner=probe)
				argv = fc.unittest_parallel_command(root, wsl=wsl)
		self.assertIn("KHITMEE_FAST_CHECK_GIT_DIR=/mnt/e/repo/.git/worktrees/example", argv)
		self.assertIn("KHITMEE_FAST_CHECK_WORK_TREE=/mnt/c/worktree", argv)
		self.assertEqual(argv[argv.index("-j") + 1], str(fc.TOOLS_TEST_PARALLEL_WORKERS))

	def test_financial_and_perf_suites_keep_sequential_discovery(self):
		self.assertEqual(fc.PYTHON_TEST_SERIAL_SUITES, (
			"apps/khitmee_ops/khitmee_ops/tests",
			"perf-suite/seeder",
			"perf-suite/k6",
			"perf-suite/offload",
			"perf-suite/reliability",
		))

	def test_windows_offload_suite_uses_wsl_posix_python_when_fcntl_is_missing(self):
		root = r"C:\work\Khitmee-ERPNext"

		def wsl_only(name):
			return "C:/Windows/System32/wsl.exe" if name in {"wsl.exe", "wsl"} else None

		argv, cwd = fc.unittest_discovery_invocation(
			root,
			"perf-suite/offload",
			os_name="nt",
			which=wsl_only,
			find_spec=lambda name: None,
		)

		self.assertEqual(cwd, root)
		self.assertEqual(argv[:3], ["wsl.exe", "-d", "KhitmeeERPNext"])
		self.assertEqual(argv[argv.index("--cd") + 1], "/mnt/c/work/Khitmee-ERPNext")
		self.assertEqual(argv[argv.index("--") + 1], "python3")
		self.assertIn("/mnt/c/work/Khitmee-ERPNext/perf-suite/offload", argv)

	def test_windows_offload_suite_fails_closed_without_fcntl_or_wsl(self):
		with self.assertRaises(RuntimeError) as raised:
			fc.unittest_discovery_invocation(
				r"C:\work\Khitmee-ERPNext",
				"perf-suite/offload",
				os_name="nt",
				which=lambda name: None,
				find_spec=lambda name: None,
			)

		self.assertIn("requires fcntl", str(raised.exception))
		self.assertIn("KhitmeeERPNext", str(raised.exception))


class TestDockerComposeInvocation(unittest.TestCase):
	def test_wsl_fallback_translates_cwd_env_file_and_compose_file_paths(self):
		cwd = r"C:\work\Khitmee-ERPNext\perf-suite\docker"

		def wsl_only(name):
			return "C:/Windows/System32/wsl.exe" if name in {"wsl.exe", "wsl"} else None

		argv, returned_cwd = fc.docker_compose_config_invocation(cwd, "2gb", overlay=True, which=wsl_only)

		self.assertEqual(returned_cwd, cwd)
		self.assertEqual(argv[:3], ["wsl.exe", "-d", "KhitmeeERPNext"])
		self.assertEqual(argv[argv.index("--cd") + 1], "/mnt/c/work/Khitmee-ERPNext/perf-suite/docker")
		self.assertEqual(argv[argv.index("--") + 1], "docker")
		self.assertEqual(argv[argv.index("--env-file") + 1], "/dev/null")
		self.assertNotIn("nul", argv)
		for expected in (
			"/mnt/c/work/Khitmee-ERPNext/perf-suite/docker/compose.base.yaml",
			"/mnt/c/work/Khitmee-ERPNext/perf-suite/docker/profile-2gb.yaml",
			"/mnt/c/work/Khitmee-ERPNext/perf-suite/docker/khitmee-ops-2gb.yaml",
		):
			self.assertIn(expected, argv)

	def test_docker_on_path_uses_native_command_and_windows_devnull(self):
		cwd = r"C:\work\Khitmee-ERPNext\perf-suite\docker"

		def docker_only(name):
			return "C:/tools/docker.exe" if name == "docker" else None

		argv, returned_cwd = fc.docker_compose_config_invocation(cwd, "4gb", which=docker_only)

		self.assertEqual(returned_cwd, cwd)
		self.assertEqual(argv[:3], ["docker", "compose", "--env-file"])
		self.assertEqual(argv[3], fc.os.devnull)
		self.assertNotIn("wsl.exe", argv)

	def test_compose_fails_closed_when_neither_docker_nor_wsl_is_available(self):
		with self.assertRaises(RuntimeError) as raised:
			fc.docker_compose_config_invocation(r"C:\work\perf-suite\docker", "2gb", which=lambda name: None)

		self.assertIn("docker is not on PATH", str(raised.exception))
		self.assertIn("wsl.exe is unavailable", str(raised.exception))
		self.assertIn("KhitmeeERPNext", str(raised.exception))


class TestVerificationEvidenceSafeguards(unittest.TestCase):
	def test_uv_bootstrap_pin_stays_in_dependency_manifest_for_cache_key_rotation(self):
		root = TOOLS_DIR.parent
		manifest = (root / "apps/khitmee_ops/pyproject.toml").read_text(encoding="utf-8")
		dev_match = re.search(r"(?ms)^dev = \[(.*?)^\]", manifest)
		self.assertIsNotNone(dev_match)
		uv_deps = re.findall(r'["\'](uv==[^"\']+)["\']', dev_match.group(1))
		self.assertEqual(len(uv_deps), 1)

		expected = {
			"ci.yml": (1, ["apps/khitmee_ops/pyproject.toml"]),
			"autoloop-gate.yml": (2, ["apps/khitmee_ops/pyproject.toml", "candidate-repo/apps/khitmee_ops/pyproject.toml"]),
		}
		for workflow, (job_count, dependency_paths) in expected.items():
			text = (root / ".github/workflows" / workflow).read_text(encoding="utf-8")
			bootstrap_pins = re.findall(r"python -m pip install (uv==[^\s]+)", text)
			self.assertEqual(bootstrap_pins, [uv_deps[0]] * job_count)
			self.assertEqual(text.count('UV_CACHE_DIR="$HOME/.cache/pip/uv"'), job_count)
			for dependency_path in dependency_paths:
				self.assertIn(f"cache-dependency-path: {dependency_path}", text)

	def test_benchmark_evidence_reports_exact_test_count_change(self):
		text = (TOOLS_DIR.parent / ".autoloop/experiments/devprod-verification-20261127-benchmarks.md").read_text(encoding="utf-8")

		self.assertIn("472 total; tools suite 149", text)
		self.assertIn("477 total; tools suite 154", text)
		self.assertIn("no baseline tests removed; 5 regression/guardrail tests added", text)



class VerifyKernelSelfCheckTests(unittest.TestCase):
	def test_self_check_runs_kernelself_and_toy_pack_in_edit_tier(self):
		command = fc.verify_kernel_self_check_command(Path("/repo"))
		self.assertEqual(command[2:5], ["/repo/tools/verify", "run", "--tier"])
		self.assertIn("edit", command)
		self.assertIn("verify.packs.kernelself", command)
		self.assertIn("verify.packs.toyledger", command)


if __name__ == "__main__":
	unittest.main()
