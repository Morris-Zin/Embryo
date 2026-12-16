from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from autoloop.guard import (
    _GIT_BIN,
    GuardError,
    git_diff_tree_entries,
    git_merge_base,
    git_merge_tree,
    git_noncanonical_tree_paths,
    verify_pr_integrity,
)
from autoloop.leases import atomic_write_json
from autoloop.state import complete_grill, init_run, lock_run, publish_contract
from autoloop.stack_model import StackContract
from autoloop.test_autoloop import (
    FakeGitHubClient,
    _create_temp_repo,
    _git,
    _template_main_sha,
    _write_lf,
)

OWNER = "Morris-Zin"
REPOSITORY = "Morris-Zin/phase2-fixture"
PR = 55
BACKSLASH = chr(92)
RAW_BACKSLASH_PATH = "dir" + BACKSLASH + "file"


def _git_bytes(repo: Path, *args: str, input_bytes: bytes | None = None) -> bytes:
    env = os.environ.copy()
    env.setdefault("GIT_AUTHOR_NAME", OWNER)
    env.setdefault("GIT_AUTHOR_EMAIL", "morris@example.com")
    env.setdefault("GIT_COMMITTER_NAME", OWNER)
    env.setdefault("GIT_COMMITTER_EMAIL", "morris@example.com")
    proc = subprocess.run(
        [_GIT_BIN, *args],
        cwd=repo,
        input=input_bytes,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(f"git {' '.join(args)} failed: {proc.stderr.decode('utf-8', errors='replace')}")
    return proc.stdout


def _raw_ls_tree(repo: Path, tree_ish: str) -> list[tuple[bytes, bytes, bytes, bytes]]:
    entries = []
    for record in _git_bytes(repo, "ls-tree", "-z", tree_ish).split(b"\0"):
        if not record:
            continue
        meta, path = record.split(b"\t", 1)
        mode, obj_type, sha = meta.split(b" ")
        entries.append((mode, obj_type, sha, path))
    return entries


def _raw_mktree(repo: Path, entries: list[tuple[bytes, bytes, bytes, bytes]]) -> str:
    def sort_key(entry: tuple[bytes, bytes, bytes, bytes]) -> bytes:
        return entry[3] + (b"/" if entry[1] == b"tree" else b"")

    rows = [
        mode + b" " + obj_type + b" " + sha + b"\t" + path + b"\0"
        for mode, obj_type, sha, path in sorted(entries, key=sort_key)
    ]
    return _git_bytes(repo, "mktree", "-z", input_bytes=b"".join(rows)).decode("ascii").strip()


def _stack_payload(run_id: str) -> dict:
    return StackContract(
        version=1,
        repository=REPOSITORY,
        pr_number=PR,
        run_id=run_id,
        final_target_ref="refs/heads/main",
        parent=None,
    ).to_canonical()


def _contract_fixture(repo: Path, run_id: str, allowed_paths: list[str], *, stacked: bool, base_sha: str) -> dict:
    init_run(
        repo,
        run_id,
        "merge gate regression",
        pr_number=PR,
        base_sha=base_sha,
        cloud_review=False,
        deep_review=False,
    )
    complete_grill(repo, run_id, summary="merge gate regression", shards={"a": allowed_paths})
    lock_run(repo, run_id, stack=_stack_payload(run_id) if stacked else None)
    return publish_contract(repo, run_id)


def _set_checkpoint_base(repo: Path, run_id: str, base_sha: str) -> None:
    checkpoint = repo / ".autoloop/runs" / f"{run_id}.json"
    state = json.loads(checkpoint.read_text(encoding="utf-8"))
    state["base_sha"] = base_sha
    atomic_write_json(checkpoint, state)


def _verify(repo: Path, base_sha: str, head_sha: str, published: dict, mode: str) -> dict:
    client = FakeGitHubClient(
        comments_by_number={
            PR: [{"author": OWNER, "body": published["comment_markdown"], "lastEditedAt": None}],
        }
    )
    return verify_pr_integrity(
        repo,
        base_sha=base_sha,
        head_sha=head_sha,
        pr_number=PR,
        pr_author="worker",
        pr_labels=["autoloop"],
        base_branch="main",
        github_client=client,
        mode=mode,
    )


def _merge_rename_fixture(
    root: Path,
    *,
    stacked: bool,
    renamed_to: str = "src/forbidden.py",
    allowed_paths: list[str] | None = None,
) -> tuple[Path, str, str, dict]:
    root.mkdir(parents=True, exist_ok=True)
    repo = _create_temp_repo(root)
    initial_base = _template_main_sha()
    run_id = "stack-merge-rename" if stacked else "legacy-merge-rename"
    _git(repo, "switch", "-c", "candidate")
    published = _contract_fixture(repo, run_id, allowed_paths or ["src/a.py"], stacked=stacked, base_sha=initial_base)
    _write_lf(repo / "src/a.py", "def a():\n    return 3\n")
    _git(repo, "add", "src/a.py", f".autoloop/runs/{run_id}.json")
    _git(repo, "commit", "-m", "candidate edits the allowed file")

    _git(repo, "switch", "main")
    _git(repo, "mv", "src/a.py", renamed_to)
    _git(repo, "commit", "-m", "main renames the file")
    moved_base = _git(repo, "rev-parse", "HEAD")
    _git(repo, "update-ref", "refs/remotes/origin/main", moved_base)

    _git(repo, "switch", "candidate")
    _set_checkpoint_base(repo, run_id, moved_base)
    _git(repo, "add", f".autoloop/runs/{run_id}.json")
    _git(repo, "commit", "-m", "bind checkpoint to the moved base")
    head = _git(repo, "rev-parse", "HEAD")
    return repo, moved_base, head, published


def _backslash_delete_fixture(root: Path, *, stacked: bool) -> tuple[Path, str, str, dict]:
    root.mkdir(parents=True, exist_ok=True)
    repo = _create_temp_repo(root)
    initial_base = _template_main_sha()
    run_id = "stack-backslash-delete" if stacked else "legacy-backslash-delete"
    published = _contract_fixture(repo, run_id, ["dir/file"], stacked=stacked, base_sha=initial_base)

    raw_blob = _git_bytes(repo, "hash-object", "-w", "--stdin", input_bytes=b"raw\n").strip()
    base_entries = _raw_ls_tree(repo, initial_base)
    base_entries.append((b"100644", b"blob", raw_blob, RAW_BACKSLASH_PATH.encode("utf-8")))
    base_tree = _raw_mktree(repo, base_entries)
    base = _git(repo, "commit-tree", base_tree, "-p", initial_base, "-m", "trusted base gains a raw backslash path")

    _set_checkpoint_base(repo, run_id, base)
    checkpoint_blob = _git(repo, "hash-object", "-w", f".autoloop/runs/{run_id}.json").encode("ascii")

    root_entries = _raw_ls_tree(repo, base)
    autoloop_entry = next(entry for entry in root_entries if entry[3] == b".autoloop")
    autoloop_entries = _raw_ls_tree(repo, autoloop_entry[2].decode("ascii"))
    runs_tree = _raw_mktree(repo, [(b"100644", b"blob", checkpoint_blob, f"{run_id}.json".encode("utf-8"))])
    autoloop_entries.append((b"040000", b"tree", runs_tree.encode("ascii"), b"runs"))
    new_autoloop_tree = _raw_mktree(repo, autoloop_entries).encode("ascii")

    head_entries = []
    for entry in root_entries:
        if entry[3] == RAW_BACKSLASH_PATH.encode("utf-8"):
            continue
        if entry[3] == b".autoloop":
            entry = (entry[0], entry[1], new_autoloop_tree, entry[3])
        head_entries.append(entry)
    head_tree = _raw_mktree(repo, head_entries)
    head = _git(repo, "commit-tree", head_tree, "-p", base, "-m", "delete the raw backslash path")
    return repo, base, head, published


class MergeGateRegressionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="autoloop-merge-gate-")))

    def test_merge_time_rename_is_rejected_in_legacy_and_stack_v1(self) -> None:
        for stacked in (False, True):
            with self.subTest(tree_hash_algorithm="stack-v1" if stacked else "legacy"):
                repo, base, head, published = _merge_rename_fixture(
                    self.root / ("stack-rename" if stacked else "legacy-rename"), stacked=stacked
                )
                merge_base = git_merge_base(repo, base, head)
                head_paths = {entry.path for entry in git_diff_tree_entries(repo, merge_base, head)}
                merge_tree = git_merge_tree(repo, base, head)
                merge_paths = {entry.path for entry in git_diff_tree_entries(repo, base, merge_tree)}
                self.assertIn("src/a.py", head_paths)
                self.assertIn("src/forbidden.py", merge_paths)

                for mode in ("preflight", "finalize"):
                    with self.subTest(mode=mode):
                        with self.assertRaisesRegex(
                            GuardError,
                            "merge result modifies paths outside FrozenContractV1 allowed_paths: src/forbidden.py",
                        ):
                            _verify(repo, base, head, published, mode)

    def test_stack_v1_merge_scope_mismatch_is_rejected_even_when_paths_are_allowed(self) -> None:
        repo, base, head, published = _merge_rename_fixture(
            self.root / "stack-allowed-rename",
            stacked=True,
            allowed_paths=["src/a.py", "src/forbidden.py"],
        )

        for mode in ("preflight", "finalize"):
            with self.subTest(mode=mode):
                with self.assertRaisesRegex(
                    GuardError,
                    "review.identity: merge result scope differs from the reviewed scoped change set: src/(a|forbidden)[.]py",
                ):
                    _verify(repo, base, head, published, mode)

    def test_merge_time_rename_into_policy_path_is_rejected_in_legacy_and_stack_v1(self) -> None:
        for stacked in (False, True):
            with self.subTest(tree_hash_algorithm="stack-v1" if stacked else "legacy"):
                repo, base, head, published = _merge_rename_fixture(
                    self.root / ("stack-policy-rename" if stacked else "legacy-policy-rename"),
                    stacked=stacked,
                    renamed_to="tools/autoloop/policy.py",
                )
                merge_tree = git_merge_tree(repo, base, head)
                merge_paths = {entry.path for entry in git_diff_tree_entries(repo, base, merge_tree)}
                self.assertIn("tools/autoloop/policy.py", merge_paths)

                for mode in ("preflight", "finalize"):
                    with self.subTest(mode=mode):
                        with self.assertRaisesRegex(
                            GuardError,
                            "critical policy paths modified without owner approval: tools/autoloop/policy.py",
                        ):
                            _verify(repo, base, head, published, mode)

    def test_old_side_backslash_path_is_rejected_in_legacy_and_stack_v1(self) -> None:
        for stacked in (False, True):
            with self.subTest(tree_hash_algorithm="stack-v1" if stacked else "legacy"):
                repo, base, head, published = _backslash_delete_fixture(
                    self.root / ("stack-backslash" if stacked else "legacy-backslash"), stacked=stacked
                )
                self.assertEqual(git_noncanonical_tree_paths(repo, base), [RAW_BACKSLASH_PATH])
                diff_paths = {entry.path for entry in git_diff_tree_entries(repo, base, head)}
                self.assertIn("dir/file", diff_paths)

                for mode in ("preflight", "finalize"):
                    with self.subTest(mode=mode):
                        with self.assertRaisesRegex(GuardError, "noncanonical path in trusted base tree"):
                            _verify(repo, base, head, published, mode)


if __name__ == "__main__":
    unittest.main()
