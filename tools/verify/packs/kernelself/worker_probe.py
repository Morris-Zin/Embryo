"""Exercise launcher verdict assembly with a deterministic process transport."""

from pathlib import Path
from unittest.mock import patch

from verify import launcher
from verify.kernel.model import LawResult, Outcome, Tier


def worker_exit(candidate, abnormal, timed_out):
	def transport(arguments, timeout_s):
		is_candidate = arguments[0] == "_candidate"
		law_id = "candidate:probe/second" if is_candidate else "first"
		path = Path(arguments[arguments.index("--out") + 1])
		launcher._write_inventory(path, launcher._WorkerInventory(
			("second",) if is_candidate else ("first",),
			("second",) if is_candidate else ("first",),
		))
		row = LawResult(law_id, Outcome.PASS, examples=1)
		launcher._write_result_verdict(path, (law_id,), (row,), Tier.PR)
		failed = abnormal and is_candidate == candidate
		return launcher._ProcessOutcome(None if failed and timed_out else int(failed), failed and timed_out, "", "")

	with (
		patch.object(launcher, "_run_verify_process", transport),
		patch.object(launcher, "_manifest_digest_or_error", return_value=("test", ())),
		patch.object(launcher, "_materialize_committed_fixtures"),
		# Canary supervision has its own laws and tests; here it would spawn real
		# worker processes for every generated example.
		patch.object(launcher, "_canary_errors", return_value=()),
	):
		verdict, _ = launcher.run_verification(
			packs=("worker_probe",), tier=Tier.PR,
			candidate_packs=("worker_candidate",) if candidate else (), candidate_label="probe",
		)
	return verdict.exit
