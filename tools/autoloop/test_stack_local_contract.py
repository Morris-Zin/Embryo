"""ADR 0010: local contract validation after a #21-style stack retarget."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from autoloop.guard import GuardError, contract_sha256, load_verified_local_contract

RUN_ID = "run-b"
STACK = {
    "version": 1,
    "repository": "o/r",
    "pr_number": 21,
    "run_id": RUN_ID,
    "final_target_ref": "refs/heads/main",
    "parent": {"repository": "o/r", "pr_number": 17, "reviewed_head_sha": "a" * 40, "run_id": "run-a"},
}


class LocalContractRetargetTests(unittest.TestCase):
    def _write(self, repo: Path, *, contract_base: str, run_base: object, stack: dict | None) -> None:
        shards = {"b": {"allowed_paths": ["src/b.py"], "checks": ["python -c pass"]}}
        contract: dict = {
            "contract_revision": 1, "base_branch": contract_base, "oracle_mismatches": {}, "shards": shards,
        }
        if stack is not None:
            contract["stack"] = stack
        runs = repo / ".autoloop" / "runs"
        trusted = repo / ".autoloop" / "trusted-contracts"
        runs.mkdir(parents=True)
        trusted.mkdir(parents=True)
        (trusted / f"{RUN_ID}.rev1.json").write_text(json.dumps(contract), encoding="utf-8")
        run = {
            "contract_revision": 1, "contract_sha256": contract_sha256(contract), "oracle_mismatches": {},
            "shards": shards,
        }
        if run_base is not None:
            run["base_branch"] = run_base
        (runs / f"{RUN_ID}.json").write_text(json.dumps(run), encoding="utf-8")

    def _load(self, **kwargs: object) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            self._write(repo, **kwargs)  # type: ignore[arg-type]
            load_verified_local_contract(repo, RUN_ID)

    def test_stack_retarget_to_final_target_is_accepted(self) -> None:
        # #21 shape: frozen on the parent branch, refresh retargeted the checkpoint to main.
        self._load(contract_base="feat/parent", run_base="main", stack=STACK)

    def test_stack_retarget_to_full_final_target_ref_is_accepted(self) -> None:
        self._load(contract_base="feat/parent", run_base="refs/heads/main", stack=STACK)

    def test_stack_retarget_to_other_branch_is_rejected(self) -> None:
        with self.assertRaisesRegex(GuardError, "base_branch does not match"):
            self._load(contract_base="feat/parent", run_base="release", stack=STACK)

    def test_stack_retarget_to_origin_prefixed_spoof_is_rejected(self) -> None:
        # A branch literally named "origin/main" is a different branch (see target-ref spoof P1).
        with self.assertRaisesRegex(GuardError, "base_branch does not match"):
            self._load(contract_base="feat/parent", run_base="origin/main", stack=STACK)

    def test_legacy_retarget_still_rejected(self) -> None:
        with self.assertRaisesRegex(GuardError, "base_branch does not match"):
            self._load(contract_base="feat/parent", run_base="main", stack=None)

    def test_legacy_default_main_unchanged(self) -> None:
        self._load(contract_base="main", run_base=None, stack=None)


if __name__ == "__main__":
    unittest.main()
