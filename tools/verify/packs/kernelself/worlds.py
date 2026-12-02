"""Kernel-under-test worlds for the adversarial kernelself pack."""

from __future__ import annotations

import importlib
import json
from dataclasses import replace
from hashlib import sha256
from pathlib import Path

from verify.kernel.model import Binding, ExitCode, Verdict

HONEST = "honest"


class KernelWorld:
	"""A small object adapter over the real kernel modules.

	The honest world delegates to the implementation under test. Defective worlds
	use the same interface but deliberately weaken one guarantee so the kernelself
	laws can prove that they notice the weakening.
	"""

	def __init__(self, variant: str = HONEST):
		self.variant = variant
		self._case_id_counter = 0

	def reset(self) -> None:
		self._case_id_counter = 0

	def snapshot(self):
		return {"variant": self.variant}

	@staticmethod
	def _module(name: str):
		return importlib.import_module(f"verify.kernel.{name}")

	@staticmethod
	def _digest_value(obj):
		digest = obj.digest
		return digest() if callable(digest) else digest

	def aggregate(self, required_ids, results, *, tier, binding=None, candidate_results=(), weakened=(), kernel_errors=()):
		module = self._module("verdict")
		effective_binding = Binding() if binding is None else binding
		if self.variant == "aggregate-kernel-error-ignored":
			kernel_errors = ()
		if self.variant == "aggregate-candidate-failure-ignored":
			candidate_results = ()
		verdict = module.aggregate(
			required_ids,
			results,
			tier=tier,
			binding=effective_binding,
			candidate_results=candidate_results,
			weakened=weakened,
			kernel_errors=kernel_errors,
		)
		if self.variant == "aggregate-missing-pass":
			missing = set(required_ids) - {result.law_id for result in results}
			if missing:
				return replace(verdict, verdict=Verdict.PASS, exit=ExitCode.PASS)
		if self.variant == "aggregate-inconclusive-pass" and verdict.verdict is Verdict.INCONCLUSIVE:
			return replace(verdict, verdict=Verdict.PASS, exit=ExitCode.PASS)
		return verdict

	def verdict_to_json(self, verdict) -> str:
		return self._module("verdict").to_json(verdict)

	def verdict_from_json(self, text: str):
		verdict = self._module("verdict").from_json(text)
		if self.variant == "verdict-roundtrip-drop":
			return replace(verdict, binding=Binding(), candidate_results=())
		return verdict

	def evidence_digest(self, result) -> str:
		digest = self._module("verdict").evidence_digest(result)
		if self.variant == "evidence-digest-duration":
			return sha256(f"{digest}:{result.duration_s}".encode()).hexdigest()
		return digest

	def worker_exit(self, candidate, abnormal, timed_out):
		from verify.packs.kernelself.worker_probe import worker_exit

		if self.variant == "worker-status-ignored":
			return ExitCode.PASS
		return worker_exit(candidate, abnormal, timed_out)

	def runner_evidence(self, case):
		from verify.packs.kernelself.runner_probe import observed_evidence

		return observed_evidence(case, self.variant, KernelWorld)

	def replay_datetime(self, original):
		codec = self._module("codec")
		replayed = codec.decode(codec.encode(original))
		return replayed.replace(fold=0) if self.variant == "datetime-fold-lost" else replayed

	def fixture_case_id_for(self, law_id: str, drawn) -> str:
		module = self._module("fixtures")
		if self.variant == "fixture-case-id-impure":
			self._case_id_counter += 1
			data = json.dumps({"law_id": law_id, "drawn": list(drawn), "counter": self._case_id_counter}, sort_keys=True, separators=(",", ":"))
			return "fx-" + sha256(data.encode("utf-8")).hexdigest()[:16]
		return module.case_id_for(law_id, drawn)

	def fixture_save(self, directory, law_id: str, law_version: int, drawn, note: str = ""):
		module = self._module("fixtures")
		if self.variant != "fixture-save-overwrites":
			return module.save_fixture(directory, law_id, law_version, drawn, note)
		case_id = module.case_id_for(law_id, drawn)
		fixture = module.Fixture(case_id=case_id, law_id=law_id, law_version=law_version, drawn=tuple(drawn), note=note)
		payload = {
			"case_id": case_id,
			"law_id": law_id,
			"law_version": law_version,
			"drawn": list(drawn),
			"note": note,
		}
		path = Path(directory) / f"{case_id}.json"
		path.write_text(json.dumps(payload, sort_keys=True, separators=(",", ":")), encoding="utf-8")
		return fixture

	def weakening_compare(self, base_matrix, candidate_matrix, base_obligations, candidate_obligations, base_levels, candidate_levels):
		module = self._module("weakening")
		if self.variant == "weakening-lost-kill-clean":
			candidate_matrix = dict(candidate_matrix)
			for cell, state in base_matrix.items():
				if state == "killed" and candidate_matrix.get(cell) != "killed":
					candidate_matrix[cell] = "killed"
		return module.compare(base_matrix, candidate_matrix, base_obligations, candidate_obligations, base_levels, candidate_levels)

	@staticmethod
	def _manifest_instance(module, entries):
		try:
			return module.Manifest(entries=entries)
		except TypeError:
			try:
				return module.Manifest(entries)
			except TypeError:
				manifest = object.__new__(module.Manifest)
				object.__setattr__(manifest, "entries", entries)
				return manifest

	def manifest_digest_for_entries(self, entries) -> str:
		module = self._module("manifest")
		normalized = {path: tuple(pair) for path, pair in entries.items()}
		if self.variant == "manifest-content-insensitive":
			normalized = {path: (pair[0], "0" * 64) for path, pair in normalized.items()}
		if self.variant == "manifest-mode-insensitive":
			normalized = {path: ("100644", pair[1]) for path, pair in normalized.items()}
		return self._digest_value(self._manifest_instance(module, normalized))

	def requires_rule_edit(self, changes):
		module = self._module("manifest")
		if self.variant == "manifest-rule-edit-open":
			changes = {
				**changes,
				"modified": (),
				"removed": (),
				"mode_changed": (),
			}
		return module.requires_rule_edit(changes)

	def reuse_or_run(self, spec, tier, key, store, run):
		module = self._module("reuse")
		if self.variant != "reuse-unsafe":
			return module.reuse_or_run(spec, tier, key, store, run)
		stored = store.get(self._digest_value(key))
		if stored is not None:
			return replace(stored, fresh=False)
		result = run()
		store.put(self._digest_value(key), result)
		return result

	def production_bound(self, observation):
		module = self._module("report")
		if self.variant == "production-bound-unconditional":
			return f"< 3/{observation.reconciled} at 95%"
		return module.production_bound(observation)
