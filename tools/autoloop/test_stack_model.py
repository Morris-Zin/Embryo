"""Focused tests for the ADR 0010 shared stack data model."""

from __future__ import annotations

from dataclasses import FrozenInstanceError, replace
from pathlib import Path
import sys
import unittest

TOOLS_DIR = Path(__file__).resolve().parents[1]
REPO_ROOT = TOOLS_DIR.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from autoloop.stack_model import (
    STACK_CONTRACT_VERSION,
    Binding,
    Dependency,
    Finding,
    FindingStage,
    FindingStatus,
    LabelEvent,
    ReviewIdentity,
    ScopedChange,
    Snapshot,
    StackContract,
    StackModelError,
    canonical_digest,
    decode_stack_contract,
    scoped_change_digest,
)

SHA_A = "a" * 40
SHA_B = "b" * 40
SHA_C = "c" * 40
SHA_D = "d" * 40
DIGEST_A = "a" * 64
DIGEST_B = "b" * 64
DIGEST_C = "c" * 64
DIGEST_D = "d" * 64
ISO_A = "2026-11-29T12:00:00Z"
ISO_B = "2026-11-29T12:05:00+00:00"


def make_dependency(**overrides):
    values = {
        "repository": "owner/repo",
        "pr_number": 17,
        "reviewed_head_sha": SHA_A,
        "run_id": "run-parent",
    }
    values.update(overrides)
    return Dependency(**values)


def make_contract(**overrides):
    values = {
        "version": STACK_CONTRACT_VERSION,
        "repository": "owner/repo",
        "pr_number": 19,
        "run_id": "run-b",
        "final_target_ref": "refs/heads/main",
        "parent": make_dependency(),
    }
    values.update(overrides)
    return StackContract(**values)


def make_identity(**overrides):
    values = {
        "run_id": "run-b",
        "contract_digest": DIGEST_A,
        "tree_hash_algorithm": "git-ls-tree-sha256-v1",
        "candidate_code_hash": DIGEST_B,
        "scoped_change_digest": DIGEST_C,
    }
    values.update(overrides)
    return ReviewIdentity(**values)


def make_scoped_change(**overrides):
    values = {
        "path": "tools/example.py",
        "old_mode": "100644",
        "new_mode": "100644",
        "old_oid": SHA_A,
        "new_oid": SHA_B,
    }
    values.update(overrides)
    return ScopedChange(**values)


def make_snapshot(**overrides):
    values = {
        "pr_number": 19,
        "base_ref": "main",
        "base_sha": SHA_C,
        "head_sha": SHA_D,
        "labels": ("owner-approved",),
        "label_events": (
            LabelEvent(label="owner-approved", actor="owner", created_at=ISO_A, action="added"),
        ),
        "head_pushed_at": ISO_A,
        "unresolved_thread_urls": ("https://github.com/owner/repo/pull/19#discussion_r1",),
        "required_contexts": ("autoloop-gate",),
        "check_runs": (("autoloop-gate", "success"), ("review", None)),
        "contract": make_contract(),
        "collected_at": ISO_B,
    }
    values.update(overrides)
    return Snapshot(**values)


def make_finding(**overrides):
    values = {
        "check_id": "checkpoint.cardinality",
        "stage": FindingStage.REVIEW,
        "status": FindingStatus.PENDING,
        "observed": "0 active checkpoints",
        "expected": "1 active checkpoint",
        "repair": "restore .autoloop/runs/run-b.json from the trusted source",
    }
    values.update(overrides)
    return Finding(**values)


class DecodeStackContractTests(unittest.TestCase):
    def test_none_and_empty_mapping_decode_legacy_none(self):
        self.assertIsNone(decode_stack_contract(None))
        self.assertIsNone(decode_stack_contract({}))

    def test_unknown_version_raises(self):
        with self.assertRaises(StackModelError):
            decode_stack_contract({"version": 2})

    def test_missing_version_raises_for_present_object(self):
        with self.assertRaises(StackModelError):
            decode_stack_contract({"repository": "owner/repo"})

    def test_non_mapping_raises(self):
        with self.assertRaises(StackModelError):
            decode_stack_contract("owner/repo")

    def test_v1_decodes_nested_parent(self):
        contract = make_contract()
        decoded = decode_stack_contract(contract.to_canonical())
        self.assertEqual(decoded, contract)
        self.assertEqual(decoded.parent, make_dependency())


class DependencyTests(unittest.TestCase):
    def test_valid_dependency_roundtrip(self):
        dependency = make_dependency()
        self.assertEqual(Dependency.from_canonical(dependency.to_canonical()), dependency)
        without_run = replace(dependency, run_id=None)
        self.assertIsNone(Dependency.from_canonical(without_run.to_canonical()).run_id)

    def test_rejects_malformed_reviewed_head_sha(self):
        for sha in ("a" * 39, "A" * 40, "g" * 40, 42):
            with self.subTest(sha=sha), self.assertRaises(StackModelError):
                make_dependency(reviewed_head_sha=sha)

    def test_rejects_non_positive_or_non_integer_pr(self):
        for pr_number in (0, -1, True, "17"):
            with self.subTest(pr_number=pr_number), self.assertRaises(StackModelError):
                make_dependency(pr_number=pr_number)

    def test_rejects_bad_repository_and_run_id(self):
        for repository in ("", "owner", "owner/name/extra", "/name", "owner/"):
            with self.subTest(repository=repository), self.assertRaises(StackModelError):
                make_dependency(repository=repository)
        for run_id in ("", 42):
            with self.subTest(run_id=run_id), self.assertRaises(StackModelError):
                make_dependency(run_id=run_id)


class StackContractTests(unittest.TestCase):
    def test_valid_contract_roundtrip(self):
        contract = make_contract()
        self.assertEqual(StackContract.from_canonical(contract.to_canonical()), contract)
        root = replace(contract, parent=None)
        self.assertIsNone(StackContract.from_canonical(root.to_canonical()).parent)

    def test_rejects_cross_repository_parent(self):
        parent = make_dependency(repository="other/repo")
        with self.assertRaises(StackModelError):
            make_contract(parent=parent)

    def test_rejects_self_dependency(self):
        parent = make_dependency(pr_number=19)
        with self.assertRaises(StackModelError):
            make_contract(parent=parent)

    def test_rejects_bad_version_and_final_target_ref(self):
        for version in (0, 2, True, "1"):
            with self.subTest(version=version), self.assertRaises(StackModelError):
                make_contract(version=version)
        for ref in ("main", "refs/heads/", "refs/tags/main", 42):
            with self.subTest(ref=ref), self.assertRaises(StackModelError):
                make_contract(final_target_ref=ref)


class BindingTests(unittest.TestCase):
    def test_live_base_binding_roundtrip(self):
        binding = Binding.live_base("refs/heads/main", SHA_A)
        self.assertEqual(binding.kind, "live_base")
        self.assertEqual(Binding.from_canonical(binding.to_canonical()), binding)

    def test_scope_anchor_binding_roundtrip(self):
        binding = Binding.scope_anchor(SHA_B)
        self.assertEqual(binding.kind, "scope_anchor")
        self.assertEqual(Binding.from_canonical(binding.to_canonical()), binding)

    def test_rejects_invalid_kind(self):
        with self.assertRaises(StackModelError):
            Binding(kind="integration", target_ref="refs/heads/main", target_sha=SHA_A)

    def test_rejects_fields_for_wrong_kind(self):
        with self.assertRaises(StackModelError):
            Binding(kind="live_base", target_ref="refs/heads/main", target_sha=SHA_A, scope_anchor_sha=SHA_B)
        with self.assertRaises(StackModelError):
            Binding(kind="live_base", target_ref="refs/heads/main")
        with self.assertRaises(StackModelError):
            Binding(kind="scope_anchor", scope_anchor_sha=SHA_B, target_ref="refs/heads/main")
        with self.assertRaises(StackModelError):
            Binding(kind="scope_anchor")


class ReviewIdentityTests(unittest.TestCase):
    def test_digest_matches_canonical_digest(self):
        identity = make_identity()
        self.assertEqual(identity.digest(), canonical_digest(identity))
        self.assertRegex(identity.digest(), r"^[0-9a-f]{64}$")

    def test_roundtrip(self):
        identity = make_identity()
        self.assertEqual(ReviewIdentity.from_canonical(identity.to_canonical()), identity)

    def test_rejects_bad_hashes_and_empty_algorithm(self):
        for field in ("contract_digest", "candidate_code_hash", "scoped_change_digest"):
            with self.subTest(field=field), self.assertRaises(StackModelError):
                make_identity(**{field: "A" * 64})
        with self.assertRaises(StackModelError):
            make_identity(tree_hash_algorithm="")

    def test_any_field_change_changes_digest(self):
        identity = make_identity()
        changed = replace(identity, candidate_code_hash=DIGEST_D)
        self.assertNotEqual(identity.digest(), changed.digest())


class ScopedChangeTests(unittest.TestCase):
    def test_add_modify_delete_entries_are_valid(self):
        add = ScopedChange(path="new.py", old_mode=None, new_mode="100644", old_oid=None, new_oid=SHA_A)
        modify = make_scoped_change()
        delete = ScopedChange(path="old.py", old_mode="100755", new_mode=None, old_oid=SHA_B, new_oid=None)
        self.assertIsNone(add.old_oid)
        self.assertEqual(modify.new_oid, SHA_B)
        self.assertIsNone(delete.new_mode)

    def test_rejects_incoherent_or_empty_sides(self):
        with self.assertRaises(StackModelError):
            ScopedChange(path="x", old_mode="100644", new_mode=None, old_oid=None, new_oid=None)
        with self.assertRaises(StackModelError):
            ScopedChange(path="x", old_mode=None, new_mode=None, old_oid=None, new_oid=None)

    def test_rejects_bad_mode_or_oid(self):
        with self.assertRaises(StackModelError):
            make_scoped_change(old_mode="999999")
        with self.assertRaises(StackModelError):
            make_scoped_change(new_oid="A" * 40)

    def test_scoped_change_digest_is_order_independent(self):
        first = make_scoped_change(path="a.py")
        second = make_scoped_change(path="b.py", old_oid=SHA_C, new_oid=SHA_D)
        self.assertEqual(scoped_change_digest([first, second]), scoped_change_digest([second, first]))
        self.assertEqual(scoped_change_digest((first, second)), scoped_change_digest(iter([second, first])))

    def test_scoped_change_digest_changes_with_any_field(self):
        first = make_scoped_change(path="a.py")
        second = make_scoped_change(path="b.py", old_oid=SHA_C, new_oid=SHA_D)
        base = scoped_change_digest([first, second])
        self.assertNotEqual(base, scoped_change_digest([replace(first, path="z.py"), second]))
        self.assertNotEqual(base, scoped_change_digest([replace(first, new_oid=SHA_D), second]))
        self.assertNotEqual(base, scoped_change_digest([first, second, first]))

    def test_scoped_change_digest_rejects_wrong_entry_type(self):
        with self.assertRaises(StackModelError):
            scoped_change_digest([{"path": "a.py"}])


class SnapshotTests(unittest.TestCase):
    def test_snapshot_accepts_pair_check_runs_and_roundtrips(self):
        snapshot = make_snapshot()
        self.assertEqual(snapshot.check_runs[0], ("autoloop-gate", "success"))
        self.assertEqual(snapshot.check_runs[1], ("review", None))
        self.assertEqual(Snapshot.from_canonical(snapshot.to_canonical()), snapshot)

    def test_snapshot_rejects_bad_shas(self):
        for field in ("base_sha", "head_sha"):
            with self.subTest(field=field), self.assertRaises(StackModelError):
                make_snapshot(**{field: "not-a-sha"})

    def test_label_event_rejects_bad_action_and_bad_iso(self):
        with self.assertRaises(StackModelError):
            LabelEvent(label="owner-approved", actor="owner", created_at=ISO_A, action="relabeled")
        with self.assertRaises(StackModelError):
            LabelEvent(label="owner-approved", actor="owner", created_at="not-a-time", action="added")

    def test_snapshot_rejects_bad_collected_at_and_contract_type(self):
        with self.assertRaises(StackModelError):
            make_snapshot(collected_at="not-a-time")
        with self.assertRaises(StackModelError):
            make_snapshot(contract={"version": 1})


class FindingTests(unittest.TestCase):
    def test_pending_blocking_stage_ordering_table(self):
        stages = (
            FindingStage.PRE_REVIEW,
            FindingStage.REVIEW,
            FindingStage.MERGE,
            FindingStage.FINAL,
        )
        for due_index, due_stage in enumerate(stages):
            finding = make_finding(stage=due_stage, status=FindingStatus.PENDING)
            for at_index, at_stage in enumerate(stages):
                with self.subTest(due=due_stage, at=at_stage):
                    self.assertEqual(finding.is_blocking_at(at_stage), at_index >= due_index)

    def test_pass_block_and_error_blocking_semantics(self):
        for stage in FindingStage:
            self.assertFalse(make_finding(status=FindingStatus.PASS).is_blocking_at(stage))
            self.assertTrue(make_finding(status=FindingStatus.BLOCK).is_blocking_at(stage))
            self.assertTrue(make_finding(status=FindingStatus.ERROR).is_blocking_at(stage))

    def test_rejects_invalid_stage_status_and_blocking_stage(self):
        with self.assertRaises(StackModelError):
            make_finding(stage="preflight")
        with self.assertRaises(StackModelError):
            make_finding(status="failed")
        with self.assertRaises(StackModelError):
            make_finding().is_blocking_at("preflight")

    def test_roundtrip_uses_string_enum_values(self):
        finding = make_finding(status=FindingStatus.BLOCK)
        canonical = finding.to_canonical()
        self.assertEqual(canonical["stage"], "review")
        self.assertEqual(canonical["status"], "block")
        self.assertEqual(Finding.from_canonical(canonical), finding)


class CanonicalSerializationTests(unittest.TestCase):
    def test_digest_is_independent_of_canonical_input_key_order(self):
        contract = make_contract()
        canonical = contract.to_canonical()
        reordered = dict(reversed(list(canonical.items())))
        decoded = StackContract.from_canonical(reordered)
        self.assertEqual(decoded, contract)
        self.assertEqual(canonical_digest(decoded), canonical_digest(contract))

    def test_required_roundtrips(self):
        records = (
            (Dependency, make_dependency()),
            (StackContract, make_contract()),
            (ReviewIdentity, make_identity()),
            (Finding, make_finding()),
        )
        for cls, record in records:
            with self.subTest(cls=cls.__name__):
                decoded = cls.from_canonical(record.to_canonical())
                self.assertEqual(decoded, record)
                self.assertEqual(canonical_digest(decoded), canonical_digest(record))

    def test_records_are_frozen(self):
        dependency = make_dependency()
        with self.assertRaises(FrozenInstanceError):
            dependency.repository = "other/repo"

    def test_canonical_digest_rejects_non_record(self):
        with self.assertRaises(StackModelError):
            canonical_digest({"not": "a record"})


if __name__ == "__main__":
    unittest.main()
