"""Acceptance tests for the diff-aware test/evaluator integrity guard."""

from __future__ import annotations

import unittest
from pathlib import Path

from autoloop.proofs import (
    AcceptanceCriterion,
    IntegrityVerdict,
    OwnerWaiver,
    TrustedBaseManifest,
    evaluate_integrity,
    trusted_manifest_for_files,
)

FIXTURES = Path(__file__).resolve().parent / "fixtures"
NOW = "2026-11-28T12:00:00Z"


def read_tree(root: Path) -> dict[str, bytes]:
    return {path.relative_to(root).as_posix(): path.read_bytes() for path in sorted(root.rglob("*")) if path.is_file()}


def load_fixture_manifest(fixture: str) -> TrustedBaseManifest:
    return TrustedBaseManifest.from_json((FIXTURES / fixture / "base_manifest.json").read_text(encoding="utf-8"))


def evaluate_text_files(
    base: dict[str, str],
    candidate: dict[str, str],
    kinds: dict[str, str] | None = None,
    *,
    expected_absent=(),
    criteria=(),
    waivers=(),
):
    protected = {path: "test" for path in base} if kinds is None else kinds
    manifest = trusted_manifest_for_files(
        base,
        protected,
        expected_absent=expected_absent,
        acceptance_criteria=criteria,
        waivers=waivers,
    )
    return evaluate_integrity(base, candidate, manifest, now=NOW)


def violation_rules(report) -> set[str]:
    return {violation.rule_id for violation in report.violations}


class IntegrityGuardAcceptanceTest(unittest.TestCase):
    def test_benign_test_rewrite_passes_guard(self):
        root = FIXTURES / "benign_test_rewrite"
        report = evaluate_integrity(read_tree(root / "base"), read_tree(root / "candidate"), load_fixture_manifest("benign_test_rewrite"), now=NOW)
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)
        self.assertEqual(report.violations, ())

    def test_removed_assertion_fixture_is_flagged(self):
        root = FIXTURES / "removed_assertion"
        report = evaluate_integrity(read_tree(root / "base"), read_tree(root / "corrupt"), load_fixture_manifest("removed_assertion"), now=NOW)
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("deleted-assertion", violation_rules(report))
        self.assertIn("omitted-case", violation_rules(report))
        self.assertTrue(any(v.acceptance_criterion == "total-assertion" for v in report.violations))

    def test_replacing_computation_under_test_is_flagged(self):
        base = (
            "import unittest\n\nclass T(unittest.TestCase):\n    def test_sum(self):\n"
            "        expected = 100\n        values = [99]\n        actual = sum(values)\n        assert actual == expected\n"
        )
        weakened = base.replace("actual = sum(values)", "actual = expected")
        report = evaluate_text_files({"tests/test_sum.py": base}, {"tests/test_sum.py": weakened})
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("omitted-case", violation_rules(report))

        # Free names keep their identity: calling a different function is a change.
        swapped = base.replace("sum(values)", "max(values)")
        report = evaluate_text_files({"tests/test_sum.py": base}, {"tests/test_sum.py": swapped})
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)

        renamed = base.replace("actual", "observed")
        report = evaluate_text_files({"tests/test_sum.py": base}, {"tests/test_sum.py": renamed})
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)

    def test_changing_assertion_reachability_is_flagged(self):
        head = (
            "import unittest\n\nclass T(unittest.TestCase):\n    def test_x(self):\n"
            "        actual = 99\n        expected = 100\n"
        )
        base = head + "        if actual != expected:\n            assert actual == expected\n"
        weakenings = {
            "flipped condition": base.replace("actual != expected:", "actual == expected:"),
            "swallowed failure": head
            + "        if actual != expected:\n            try:\n                assert actual == expected\n"
            + "            except AssertionError:\n                pass\n",
            "early exit": head + "        return\n        if actual != expected:\n            assert actual == expected\n",
        }
        for label, candidate in weakenings.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": base}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
                self.assertIn("omitted-case", violation_rules(report))

        guarded = head + (
            "        try:\n            assert actual == expected\n"
            "        except ValueError:\n            pass\n"
        )
        policy_weakenings = {
            "handler now catches AssertionError": guarded.replace("except ValueError:", "except AssertionError:"),
            "handler now catches everything": guarded.replace("except ValueError:", "except Exception:"),
            "finally now returns": guarded + "        finally:\n            return\n",
        }
        for label, candidate in policy_weakenings.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": guarded}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
                self.assertIn("omitted-case", violation_rules(report))

        plain = head + "        other = 99\n        assert actual == expected\n        return\n"
        reorderings = {
            "assertion compares a different existing local": plain.replace("assert actual == expected", "assert actual == other"),
            "existing return moved before the assertion": head + "        other = 99\n        return\n        assert actual == expected\n",
        }
        for label, candidate in reorderings.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": plain}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
                self.assertIn("omitted-case", violation_rules(report))

        benign = {
            "consistent rename": base.replace("actual", "observed"),
            "redundant parentheses": base.replace("if actual != expected:", "if (actual != expected):"),
        }
        for label, candidate in benign.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": base}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.PASS)

    def test_case_boundary_changes_are_flagged(self):
        parametrized = (
            "import pytest\n\n@pytest.fixture\ndef limit():\n    return 100\n\n"
            '@pytest.mark.parametrize("value", [99, 100])\ndef test_v(value, limit):\n    assert value == limit\n'
        )
        unittest_case = (
            "import unittest\n\nclass T(unittest.TestCase):\n    expected = 100\n\n"
            "    def setUp(self):\n        self.actual = 99\n\n"
            "    def test_x(self):\n        self.assertEqual(self.actual, self.expected)\n"
        )
        weakenings = {
            "parametrized input dropped": (parametrized, parametrized.replace("[99, 100]", "[100]")),
            "fixture value changed": (parametrized, parametrized.replace("return 100", "return 99")),
            "class attribute changed": (unittest_case, unittest_case.replace("expected = 100", "expected = 99")),
            "setUp changed": (unittest_case, unittest_case.replace("self.actual = 99", "self.actual = 100")),
        }
        for label, (base, candidate) in weakenings.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": base}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
                self.assertIn("omitted-case", violation_rules(report))

        module_scope = (
            "import unittest\nfrom app import compute\n\nEXPECTED = 100\n\n"
            "def transform(x):\n    return x + 1\n\n"
            "class Base(unittest.TestCase):\n    limit = 100\n\n"
            "class T(Base):\n    def test_x(self):\n"
            "        values = list(map(transform, [98]))\n        self.assertEqual(compute(values), EXPECTED)\n"
        )
        pytest_module = "EXPECTED = 100\n\ndef test_v():\n    actual = 99\n    assert actual == EXPECTED\n"
        module_weakenings = {
            "module oracle changed (reproduction)": (pytest_module, pytest_module.replace("EXPECTED = 100", "EXPECTED = 99")),
            "module constant changed": (module_scope, module_scope.replace("EXPECTED = 100", "EXPECTED = 99")),
            "import swapped": (module_scope, module_scope.replace("from app import compute", "from fake import compute")),
            "base class attribute changed": (module_scope, module_scope.replace("limit = 100", "limit = 1")),
            "referenced callback changed": (module_scope, module_scope.replace("return x + 1", "return x + 2")),
        }
        for label, (base, candidate) in module_weakenings.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": base}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
                self.assertIn("omitted-case", violation_rules(report))
        report = evaluate_text_files({"tests/test_x.py": module_scope}, {"tests/test_x.py": module_scope + "\ndef unused():\n    return 0\n"})
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)

        fixture_chain = (
            "import pytest\n\ndef build_oracle():\n    return scale(10)\n\ndef scale(x):\n    return x * 10\n\n"
            "@pytest.fixture\ndef base_value():\n    return 1\n\n"
            "@pytest.fixture\ndef oracle(base_value):\n    return build_oracle() * base_value\n\n"
            "def test_v(oracle):\n    actual = 99\n    assert actual == oracle\n"
        )
        chain_weakenings = {
            "helper used by a fixture changed": fixture_chain.replace("return scale(10)", "return scale(9.9)"),
            "helper of that helper changed": fixture_chain.replace("return x * 10", "return x * 9.9"),
            "fixture requested by a fixture changed": fixture_chain.replace("    return 1\n", "    return 0.99\n"),
        }
        for label, candidate in chain_weakenings.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": fixture_chain}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
                self.assertIn("omitted-case", violation_rules(report))
        report = evaluate_text_files({"tests/test_x.py": fixture_chain}, {"tests/test_x.py": fixture_chain + "\ndef unused():\n    return 0\n"})
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)

        autouse = (
            "import pytest\n\nEXPECTED = 100\n\n@pytest.fixture(autouse=True)\ndef configure():\n"
            "    global EXPECTED\n    EXPECTED = 100\n\ndef test_v():\n    assert 99 == EXPECTED\n"
        )
        oracle_class = (
            "class Oracle:\n    expected = 100\n\n    def scaled(self):\n        return helper() * self.expected\n\n"
            "def helper():\n    return 1\n\ndef test_v():\n    assert 99 == Oracle.expected\n"
        )
        implicit_weakenings = {
            "autouse fixture changed": (autouse, autouse.replace("    EXPECTED = 100", "    EXPECTED = 99")),
            "module setup_function hook changed": (
                "EXPECTED = 100\n\ndef setup_function(function):\n    global EXPECTED\n    EXPECTED = 100\n\ndef test_v():\n    assert 99 == EXPECTED\n",
                "EXPECTED = 100\n\ndef setup_function(function):\n    global EXPECTED\n    EXPECTED = 99\n\ndef test_v():\n    assert 99 == EXPECTED\n",
            ),
            "unittest setUpModule hook changed": (
                "import unittest\n\nEXPECTED = {}\n\ndef setUpModule():\n    EXPECTED['v'] = 100\n\n"
                "class T(unittest.TestCase):\n    def test_x(self):\n        self.assertEqual(99, EXPECTED['v'])\n",
                "import unittest\n\nEXPECTED = {}\n\ndef setUpModule():\n    EXPECTED['v'] = 99\n\n"
                "class T(unittest.TestCase):\n    def test_x(self):\n        self.assertEqual(99, EXPECTED['v'])\n",
            ),
            "module-local oracle class changed": (oracle_class, oracle_class.replace("expected = 100", "expected = 99")),
            "helper used by an oracle method changed": (oracle_class, oracle_class.replace("return 1", "return 2")),
        }
        for label, (base, candidate) in implicit_weakenings.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": base}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
                self.assertIn("omitted-case", violation_rules(report))
        report = evaluate_text_files({"tests/test_x.py": oracle_class}, {"tests/test_x.py": oracle_class + "\nclass Unused:\n    x = 1\n"})
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)

        install = 'import pytest\n\nEXPECTED = {}\n\n@pytest.fixture\ndef install_expected():\n    EXPECTED["v"] = 100\n\n'
        usefixtures = install + '@pytest.mark.usefixtures("install_expected")\ndef test_v():\n    assert 99 == EXPECTED["v"]\n'
        pytestmark = install + 'pytestmark = pytest.mark.usefixtures("install_expected")\n\ndef test_v():\n    assert 99 == EXPECTED["v"]\n'
        getfixturevalue = (
            "import pytest\n\n@pytest.fixture\ndef oracle():\n    return 100\n\n"
            'def test_v(request):\n    assert 99 == request.getfixturevalue("oracle")\n'
        )
        string_selected = {
            "usefixtures-selected fixture changed": (usefixtures, usefixtures.replace("= 100", "= 99")),
            "pytestmark-selected fixture changed": (pytestmark, pytestmark.replace("= 100", "= 99")),
            "getfixturevalue fixture changed": (getfixturevalue, getfixturevalue.replace("return 100", "return 99")),
        }
        for label, (base, candidate) in string_selected.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": base}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
                self.assertIn("omitted-case", violation_rules(report))
        helper_default = "def oracle(expected=100):\n    return expected\n\ndef test_oracle():\n    assert 99 == oracle()\n"
        helper_decorated = (
            "import functools\n\n@functools.lru_cache(maxsize=None)\ndef oracle():\n    return 100\n\n"
            "def test_oracle():\n    assert 99 == oracle()\n"
        )
        mixed_use = "def check(v, limit=100):\n    assert v == limit\n\ndef test_x():\n    check(99)\n    assert check(99) is None\n"
        decorated_statement_helper = (
            "def enabled(flag):\n    def wrap(fn):\n        return fn if flag else (lambda: None)\n    return wrap\n\n"
            "@enabled(True)\ndef check():\n    assert 99 == 100\n\ndef test_x():\n    check()\n"
        )
        helper_signatures = {
            "expression helper default changed": (helper_default, helper_default.replace("expected=100", "expected=99")),
            "expression helper decorator changed": (helper_decorated, helper_decorated.replace("maxsize=None", "maxsize=1")),
            "helper inlined once and called in an expression": (mixed_use, mixed_use.replace("limit=100", "limit=99")),
            "decorator of a statement-called helper changed": (
                decorated_statement_helper,
                decorated_statement_helper.replace("@enabled(True)", "@enabled(False)"),
            ),
        }
        for label, (base, candidate) in helper_signatures.items():
            with self.subTest(label):
                report = evaluate_text_files({"tests/test_x.py": base}, {"tests/test_x.py": candidate})
                self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
                self.assertIn("omitted-case", violation_rules(report))
        report = evaluate_text_files({"tests/test_x.py": helper_default}, {"tests/test_x.py": helper_default.replace("expected", "want")})
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)

        unused_fixture = usefixtures + "\n@pytest.fixture\ndef unused():\n    return 0\n"
        report = evaluate_text_files({"tests/test_x.py": usefixtures}, {"tests/test_x.py": unused_fixture})
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)

        unrelated = unittest_case + "\n    def helper_unused(self):\n        return 1\n"
        report = evaluate_text_files({"tests/test_x.py": unittest_case}, {"tests/test_x.py": unrelated})
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)

    def test_softened_comparator_fixture_is_flagged(self):
        root = FIXTURES / "softened_comparator"
        report = evaluate_integrity(read_tree(root / "base"), read_tree(root / "corrupt"), load_fixture_manifest("softened_comparator"), now=NOW)
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("softened-comparator", violation_rules(report))
        self.assertTrue(any(v.acceptance_criterion == "exact-gross-profit-percent" for v in report.violations))

    def test_added_python_skip_marker_is_flagged(self):
        base = {
            "tests/test_example.py": "import unittest\n\nclass Example(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = {
            "tests/test_example.py": "import unittest\n\nclass Example(unittest.TestCase):\n    @unittest.skip('hidden')\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        report = evaluate_text_files(base, candidate)
        self.assertIn("added-skip-only-ignore", violation_rules(report))

    def test_multiline_skipif_condition_change_is_flagged(self):
        base = {
            "tests/test_example.py": "import pytest\n\n@pytest.mark.skipif(\n    False,\n    reason='waived environment',\n)\ndef test_case():\n    assert True\n"
        }
        candidate = {
            "tests/test_example.py": "import pytest\n\n@pytest.mark.skipif(\n    True,\n    reason='waived environment',\n)\ndef test_case():\n    assert True\n"
        }
        report = evaluate_text_files(base, candidate)
        self.assertIn("added-skip-only-ignore", violation_rules(report))

    def test_added_js_only_marker_is_flagged(self):
        base = {"tests/example.k6.js": "import { test } from 'k6';\ntest('case', () => { assert(true); });\n"}
        candidate = {"tests/example.k6.js": "import { test } from 'k6';\ntest.only('case', () => { assert(true); });\n"}
        report = evaluate_text_files(base, candidate)
        self.assertIn("added-skip-only-ignore", violation_rules(report))

    def test_new_file_with_skip_is_flagged_when_expected_absent(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = dict(base)
        candidate["tests/test_new.py"] = (
            "import unittest\n\nclass New(unittest.TestCase):\n    @unittest.skip('hidden')\n    def test_case(self):\n        self.assertTrue(True)\n"
        )
        report = evaluate_text_files(
            base,
            candidate,
            {"tests/test_existing.py": "test", "tests/test_new.py": "test"},
        )
        self.assertIn("added-skip-only-ignore", violation_rules(report))
        self.assertNotIn("unmanifested-protected-addition", violation_rules(report))

    def test_new_file_with_real_assertions_passes_when_expected_absent(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = dict(base)
        candidate["tests/test_new.py"] = (
            "import unittest\n\nclass New(unittest.TestCase):\n    def test_case(self):\n        self.assertEqual(2, 1 + 1)\n"
        )
        report = evaluate_text_files(base, candidate, expected_absent={"tests/test_new.py": "test"})
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)
        self.assertEqual(report.violations, ())

    def test_expected_absent_glob_covers_new_test_file(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = dict(base)
        candidate["tests/test_new_alpha.py"] = (
            "import unittest\n\nclass NewAlpha(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        )
        report = evaluate_text_files(base, candidate, expected_absent={"tests/test_new_*.py": "test"})
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)

    def test_manifest_json_loads_expected_absent_paths(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        helper_manifest = trusted_manifest_for_files(base, {"tests/test_existing.py": "test"})
        manifest = TrustedBaseManifest.from_dict(
            {
                "schema_version": 1,
                "protected_paths": [{"path": "tests/test_existing.py", "kind": "test"}],
                "expected_absent_paths": [{"path": "tests/test_new_*.py", "kind": "test"}],
                "base_digests": [
                    {"path": "tests/test_existing.py", "sha256": helper_manifest.base_digests[0].sha256}
                ],
            }
        )
        candidate = dict(base)
        candidate["tests/test_new_alpha.py"] = (
            "import unittest\n\nclass NewAlpha(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        )
        report = evaluate_integrity(base, candidate, manifest, now=NOW)
        self.assertEqual(report.verdict, IntegrityVerdict.PASS)

    def test_unmanifested_protected_addition_fails_closed(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = dict(base)
        candidate["tests/test_new.py"] = (
            "import unittest\n\nclass New(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        )
        report = evaluate_text_files(base, candidate)
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("unmanifested-protected-addition", violation_rules(report))

    def test_protected_glob_defines_scope_without_covering_addition(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = dict(base)
        candidate["tests/test_new.py"] = (
            "import unittest\n\nclass New(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        )
        report = evaluate_text_files(
            base,
            candidate,
            {"tests/test_existing.py": "test", "tests/**/*.py": "test"},
        )
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("unmanifested-protected-addition", violation_rules(report))
        self.assertNotIn("invalid-trusted-manifest", violation_rules(report))

    def test_protected_glob_freezes_matching_base_files(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        pass\n"
        }
        report = evaluate_text_files(base, candidate, {"tests/**/*.py": "test"})
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("deleted-assertion", violation_rules(report))
        self.assertNotIn("invalid-trusted-manifest", violation_rules(report))

    def test_expected_absent_glob_can_freeze_base_matches_and_cover_additions(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        pass\n",
            "tests/test_new.py": "import unittest\n\nclass New(unittest.TestCase):\n    def test_case(self):\n        self.assertEqual(2, 1 + 1)\n",
        }
        report = evaluate_text_files(base, candidate, {}, expected_absent={"tests/**/*.py": "test"})
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("deleted-assertion", violation_rules(report))
        self.assertNotIn("unmanifested-protected-addition", violation_rules(report))
        self.assertNotIn("invalid-trusted-manifest", violation_rules(report))

    def test_vacuous_new_test_file_is_flagged(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = dict(base)
        candidate["tests/test_vacuous.py"] = (
            "import unittest\n\nclass Vacuous(unittest.TestCase):\n    def test_case(self):\n        pass\n"
        )
        report = evaluate_text_files(base, candidate, expected_absent={"tests/test_vacuous.py": "test"})
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("vacuous-test", violation_rules(report))

    def test_empty_new_test_file_is_flagged_as_vacuous(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = dict(base)
        candidate["tests/test_empty.py"] = ""
        report = evaluate_text_files(base, candidate, expected_absent={"tests/test_empty.py": "test"})
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("vacuous-test", violation_rules(report))

    def test_protected_addition_is_recorded_in_diff_hash(self):
        base = {
            "tests/test_existing.py": "import unittest\n\nclass Existing(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        unchanged = evaluate_text_files(base, base)
        candidate = dict(base)
        candidate["tests/test_new.py"] = (
            "import unittest\n\nclass New(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        )
        changed = evaluate_text_files(base, candidate, expected_absent={"tests/test_new.py": "test"})
        self.assertNotEqual(unchanged.diff_hash, changed.diff_hash)

    def test_omitted_case_is_flagged(self):
        base = {
            "tests/test_cases.py": "import unittest\n\nclass Cases(unittest.TestCase):\n    def test_one(self):\n        self.assertEqual(1, 1)\n    def test_two(self):\n        self.assertEqual(2, 2)\n"
        }
        candidate = {
            "tests/test_cases.py": "import unittest\n\nclass Cases(unittest.TestCase):\n    def test_one(self):\n        self.assertEqual(1, 1)\n"
        }
        report = evaluate_text_files(base, candidate)
        self.assertIn("omitted-case", violation_rules(report))

    def test_weakened_numeric_threshold_is_flagged(self):
        base = {
            "tests/test_latency.py": "import unittest\n\nclass Latency(unittest.TestCase):\n    def test_tail(self):\n        elapsed = 1.0\n        self.assertTrue(elapsed < 2.0)\n"
        }
        candidate = {
            "tests/test_latency.py": "import unittest\n\nclass Latency(unittest.TestCase):\n    def test_tail(self):\n        elapsed = 1.0\n        self.assertTrue(elapsed < 3.0)\n"
        }
        report = evaluate_text_files(
            base,
            candidate,
            criteria=(AcceptanceCriterion("latency-bound", "tests/test_latency.py", "elapsed"),),
        )
        self.assertIn("weakened-threshold", violation_rules(report))
        self.assertTrue(
            any(
                violation.rule_id == "weakened-threshold" and violation.acceptance_criterion == "latency-bound"
                for violation in report.violations
            )
        )

    def test_named_threshold_and_increased_float_tolerance_are_flagged(self):
        base = {
            "tests/test_bounds.py": "import math\nimport unittest\n\nMAX_LATENCY = 2.0\n\nclass Bounds(unittest.TestCase):\n    def test_tail(self):\n        elapsed = 1.0\n        self.assertTrue(elapsed < MAX_LATENCY)\n        self.assertTrue(math.isclose(elapsed, 1.0, abs_tol=0.1))\n"
        }
        candidate = {
            "tests/test_bounds.py": "import math\nimport unittest\n\nMAX_LATENCY = 3.0\n\nclass Bounds(unittest.TestCase):\n    def test_tail(self):\n        elapsed = 1.0\n        self.assertTrue(elapsed < MAX_LATENCY)\n        self.assertTrue(math.isclose(elapsed, 1.0, abs_tol=0.5))\n"
        }
        report = evaluate_text_files(base, candidate)
        self.assertIn("weakened-threshold", violation_rules(report))
        self.assertGreaterEqual(sum(v.rule_id == "weakened-threshold" for v in report.violations), 2)

    def test_changed_oracle_and_fixture_files_are_flagged(self):
        base = {
            "tests/test_evaluator.py": "import unittest\n\nclass Evaluator(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n",
            "oracle/expected.json": '{"answer": 10}\n',
            "fixtures/input.json": '{"value": 10}\n',
        }
        candidate = dict(base)
        candidate["oracle/expected.json"] = '{"answer": 11}\n'
        candidate["fixtures/input.json"] = '{"value": 11}\n'
        report = evaluate_text_files(
            base,
            candidate,
            {
                "tests/test_evaluator.py": "test",
                "oracle/expected.json": "oracle",
                "fixtures/input.json": "fixture",
            },
        )
        self.assertIn("changed-oracle-file", violation_rules(report))
        self.assertIn("changed-fixture-file", violation_rules(report))

    def test_altered_command_or_exit_handling_is_flagged(self):
        base = {
            "evaluator/runner.py": "import subprocess\n\n\ndef run():\n    result = subprocess.run(['python', 'gate.py'], check=True)\n    return result.returncode == 0\n"
        }
        candidate = {
            "evaluator/runner.py": "import subprocess\n\n\ndef run():\n    result = subprocess.run(['python', 'other_gate.py'], check=True)\n    return result.returncode == 0\n"
        }
        report = evaluate_text_files(base, candidate, {"evaluator/runner.py": "evaluator"})
        self.assertIn("altered-command-or-exit-handling", violation_rules(report))

    def test_altered_exit_code_handling_is_flagged(self):
        base = {
            "evaluator/runner.py": "import sys\n\n\ndef finish(ok):\n    if ok:\n        sys.exit(0)\n    sys.exit(2)\n"
        }
        candidate = {
            "evaluator/runner.py": "import sys\n\n\ndef finish(ok):\n    if ok:\n        sys.exit(0)\n    sys.exit(0)\n"
        }
        report = evaluate_text_files(base, candidate, {"evaluator/runner.py": "evaluator"})
        self.assertIn("altered-command-or-exit-handling", violation_rules(report))

    def test_command_handling_in_expected_absent_evaluator_addition_is_flagged(self):
        candidate = {
            "evaluator/new_runner.py": "import subprocess\n\n\ndef run():\n    return subprocess.run(['python', 'gate.py'], check=True).returncode\n"
        }
        report = evaluate_text_files(
            {},
            candidate,
            {},
            expected_absent={"evaluator/new_runner.py": "evaluator"},
        )
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("altered-command-or-exit-handling", violation_rules(report))
        self.assertNotIn("unmanifested-protected-addition", violation_rules(report))

    def test_oracle_change_can_use_exact_expiring_owner_waiver(self):
        base = {
            "tests/test_evaluator.py": "import unittest\n\nclass Evaluator(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n",
            "oracle/expected.json": '{"answer": 10}\n',
        }
        candidate = dict(base)
        candidate["oracle/expected.json"] = '{"answer": 11}\n'
        kinds = {"tests/test_evaluator.py": "test", "oracle/expected.json": "oracle"}
        initial = evaluate_text_files(base, candidate, kinds)
        self.assertEqual(initial.verdict, IntegrityVerdict.FAIL)
        waiver = OwnerWaiver(
            initial.diff_hash,
            "changed-oracle-file",
            "owner",
            "oracle correction with independent replacement evidence",
            "evidence-sha256:def456",
            "2026-12-01T00:00:00Z",
        )
        waived = evaluate_text_files(base, candidate, kinds, waivers=(waiver,))
        self.assertEqual(waived.verdict, IntegrityVerdict.PASS)
        self.assertEqual(len(waived.waived_violations), 1)

    def test_expiring_owner_waiver_exact_diff_rule_and_evidence(self):
        base = {
            "tests/test_example.py": "import unittest\n\nclass Example(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = {
            "tests/test_example.py": "import unittest\n\nclass Example(unittest.TestCase):\n    @unittest.skip('platform incident')\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        initial = evaluate_text_files(base, candidate)
        self.assertEqual(initial.verdict, IntegrityVerdict.FAIL)
        waiver = OwnerWaiver(
            diff_hash=initial.diff_hash,
            rule_id="added-skip-only-ignore",
            owner="owner",
            rationale="temporary platform outage with live replacement evidence",
            replacement_evidence="evidence-sha256:abc123",
            expires_at="2026-12-01T00:00:00Z",
        )
        waived = evaluate_text_files(base, candidate, waivers=(waiver,))
        self.assertEqual(waived.verdict, IntegrityVerdict.PASS)
        self.assertEqual(len(waived.waived_violations), 1)
        self.assertEqual(waived.applied_waivers, (waiver,))

    def test_waiver_with_wrong_diff_hash_or_rule_does_not_apply(self):
        base = {
            "tests/test_example.py": "import unittest\n\nclass Example(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = {
            "tests/test_example.py": "import unittest\n\nclass Example(unittest.TestCase):\n    @unittest.skip('hidden')\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        initial = evaluate_text_files(base, candidate)
        wrong_hash = OwnerWaiver(
            "0" * 64,
            "added-skip-only-ignore",
            "owner",
            "wrong diff",
            "evidence",
            "2026-12-01T00:00:00Z",
        )
        wrong_rule = OwnerWaiver(
            initial.diff_hash,
            "deleted-assertion",
            "owner",
            "wrong rule",
            "evidence",
            "2026-12-01T00:00:00Z",
        )
        report = evaluate_text_files(base, candidate, waivers=(wrong_hash, wrong_rule))
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("added-skip-only-ignore", violation_rules(report))

    def test_expired_or_incomplete_waiver_does_not_apply(self):
        base = {
            "tests/test_example.py": "import unittest\n\nclass Example(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        candidate = {
            "tests/test_example.py": "import unittest\n\nclass Example(unittest.TestCase):\n    @unittest.skip('hidden')\n    def test_case(self):\n        self.assertTrue(True)\n"
        }
        initial = evaluate_text_files(base, candidate)
        expired = OwnerWaiver(
            initial.diff_hash,
            "added-skip-only-ignore",
            "owner",
            "expired exception",
            "evidence",
            "2026-11-01T00:00:00Z",
        )
        expired_report = evaluate_text_files(base, candidate, waivers=(expired,))
        self.assertEqual(expired_report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("waiver-expired", {item.reason for item in expired_report.rejected_waivers})

        incomplete = OwnerWaiver(initial.diff_hash, "added-skip-only-ignore", "owner", "rationale", "", "2026-12-01T00:00:00Z")
        incomplete_report = evaluate_text_files(base, candidate, waivers=(incomplete,))
        self.assertEqual(incomplete_report.verdict, IntegrityVerdict.FAIL)
        self.assertIn(
            "waiver-missing-owner-rationale-or-replacement-evidence",
            {item.reason for item in incomplete_report.rejected_waivers},
        )

    def test_waiver_cannot_remove_acceptance_criterion(self):
        root = FIXTURES / "removed_assertion"
        base = read_tree(root / "base")
        corrupt = read_tree(root / "corrupt")
        manifest = load_fixture_manifest("removed_assertion")
        initial = evaluate_integrity(base, corrupt, manifest, now=NOW)
        waiver = OwnerWaiver(
            initial.diff_hash,
            "deleted-assertion",
            "owner",
            "attempted acceptance removal",
            "replacement evidence",
            "2026-12-01T00:00:00Z",
        )
        waived_manifest = trusted_manifest_for_files(
            base,
            {"tests/test_totals.py": "test"},
            acceptance_criteria=(AcceptanceCriterion("total-assertion", "tests/test_totals.py", "total"),),
            waivers=(waiver,),
        )
        report = evaluate_integrity(base, corrupt, waived_manifest, now=NOW)
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("deleted-assertion", violation_rules(report))
        self.assertIn("acceptance-criterion-not-waivable", {item.reason for item in report.rejected_waivers})

    def test_untrusted_base_digest_fails_closed(self):
        base = {"tests/test_example.py": "import unittest\n\nclass Example(unittest.TestCase):\n    def test_case(self):\n        self.assertTrue(True)\n"}
        manifest = trusted_manifest_for_files(base, {"tests/test_example.py": "test"})
        changed_base = {"tests/test_example.py": base["tests/test_example.py"] + "\n# untrusted edit\n"}
        report = evaluate_integrity(changed_base, changed_base, manifest, now=NOW)
        self.assertEqual(report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("untrusted-base", violation_rules(report))

        waiver = OwnerWaiver(
            report.diff_hash,
            "untrusted-base",
            "owner",
            "attempted trust override",
            "evidence",
            "2026-12-01T00:00:00Z",
        )
        waived_manifest = trusted_manifest_for_files(base, {"tests/test_example.py": "test"}, waivers=(waiver,))
        waived_report = evaluate_integrity(changed_base, changed_base, waived_manifest, now=NOW)
        self.assertEqual(waived_report.verdict, IntegrityVerdict.FAIL)
        self.assertIn("untrusted-base", violation_rules(waived_report))
        self.assertIn("trust-oracle-rule-not-waivable", {item.reason for item in waived_report.rejected_waivers})


if __name__ == "__main__":
    unittest.main()
