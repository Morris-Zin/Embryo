"""Shared helpers for kernelself law modules."""

from __future__ import annotations

from verify.kernel.model import LawResult, Level, Outcome


def _pass_result(law_id: str, examples: int = 1) -> LawResult:
	return LawResult(law_id=law_id, outcome=Outcome.PASS, examples=examples, level=Level.TESTED)


def _report_is_clean(report) -> bool:
	is_clean = report.is_clean
	return is_clean() if callable(is_clean) else is_clean


class _CountingStore:
	def __init__(self, stored):
		self.stored = stored
		self.gets = 0
		self.puts = 0

	def get(self, key_digest):
		self.gets += 1
		return self.stored

	def put(self, key_digest, result) -> None:
		self.puts += 1


def _reuse_key(module):
	return module.ReuseKey(
		code_tree="tree",
		tooling_digest="tooling",
		judge_manifest_digest="manifest",
		argv=(),
		interpreter="python",
		deps_lock_digest="deps",
		env=(),
		platform="test",
		schema_version=1,
		extra_inputs=(),
	)


def _fresh_runner(calls, result):
	def run():
		calls.append(True)
		return result

	return run
