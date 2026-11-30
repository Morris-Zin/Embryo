"""Aggregate Phase 2 shadow-verification observations for issue #22.

The report accepts the evidence available from the trusted gate today:

* the exact stderr line emitted by ``guard.verify_phase2``:
  ``SHADOW-DIVERGENCE <obligation>: legacy=<True|False> verification=<True|False> digest=<64 hex>``
* the pretty JSON emitted by ``cli.py verify-pr-integrity --shadow-verification``,
  including ``shadow_integrated`` and ``shadow_merge_eligibility`` objects
* explicit observation JSON objects using the ``ShadowObservation`` field names

Reasons use stable prefixes so aggregation does not need natural-language
matching: ``error:`` for verifier errors and ``missing-evidence:`` for absent,
unreadable or stale evidence. The module is intentionally stdlib-only.
"""

from __future__ import annotations

import argparse
import json
import json.decoder
import re
import sys
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

DEFAULT_VERIFIER_VERSION = "guard-phase2-shadow-v1"
PROMOTION_RUN_THRESHOLD = 20
PROMOTION_DEFECT_THRESHOLD = 2

# Exact format emitted at tools/autoloop/guard.py verify_phase2. Boolean casing is
# intentional: Python's str(bool) is part of the current wire format.
DIVERGENCE_RE = re.compile(
    r"SHADOW-DIVERGENCE\s+(?P<obligation>\S+):\s+"
    r"legacy=(?P<legacy>True|False)\s+"
    r"verification=(?P<advisory>True|False)\s+"
    r"digest=(?P<digest>[0-9a-f]{64})(?=\s|$)"
)
LEGACY_RESULT_RE = {
    "integrated": re.compile(r"--legacy-integrated-result(?:=|\s+)['\"]?(?P<result>success|failure)\b"),
    "merge_eligibility": re.compile(r"--legacy-finalize-result(?:=|\s+)['\"]?(?P<result>success|failure)\b"),
}


@dataclass(frozen=True)
class ShadowObservation:
    run_id: str
    pr: int
    head_sha: str
    obligation: str
    verifier_version: str
    legacy_verdict: bool | None
    advisory_verdict: bool | None
    reason: str
    artifact_url: str
    observed_at: str

    def identity(self) -> tuple[str, int, str, str, str]:
        """Identity used for retry deduplication (frozen by ADR 0010)."""

        return (self.run_id, self.pr, self.head_sha, self.obligation, self.verifier_version)

    def missing_required_evidence(self) -> bool:
        return not (
            self.run_id
            and self.pr > 0
            and len(self.head_sha) == 40
            and self.artifact_url
            and self.observed_at
        )

    def verifier_error(self) -> bool:
        return any(part.startswith("error:") for part in self.reason.split("; "))

    def missing_evidence(self) -> bool:
        return any(part.startswith("missing-evidence:") for part in self.reason.split("; ")) or self.missing_required_evidence()

    def complete(self) -> bool:
        return (
            self.legacy_verdict is not None
            and self.advisory_verdict is not None
            and not self.verifier_error()
            and not self.missing_evidence()
        )


@dataclass(frozen=True)
class _Divergence:
    obligation: str
    legacy: bool
    advisory: bool
    digest: str
    observed_at: str = ""


def _parse_bool_text(value: str) -> bool:
    if value == "True":
        return True
    if value == "False":
        return False
    raise ValueError(f"invalid shadow verdict Boolean {value!r}")


def parse_divergence_line(line: str) -> dict[str, Any] | None:
    """Parse one current-format ``SHADOW-DIVERGENCE`` line, if present."""

    match = DIVERGENCE_RE.search(line)
    if match is None:
        return None
    return {
        "obligation": match.group("obligation"),
        "legacy": _parse_bool_text(match.group("legacy")),
        "advisory": _parse_bool_text(match.group("advisory")),
        "digest": match.group("digest"),
    }


def _coerce_verdict(value: Any) -> bool | None:
    if type(value) is bool:
        return value
    if value is None:
        return None
    if isinstance(value, str):
        normalized = value.strip().lower()
        if normalized in {"pass", "passed", "success", "true", "ok"}:
            return True
        if normalized in {"block", "blocked", "failure", "failed", "false"}:
            return False
    raise ValueError(f"invalid verdict value {value!r}")


def _coerce_pr(value: Any) -> int:
    if type(value) is int and value >= 0:
        return value
    if isinstance(value, str) and value.isdigit():
        return int(value)
    raise ValueError(f"invalid PR number {value!r}")


def _observation_from_mapping(obj: Mapping[str, Any], *, default_observed_at: str) -> ShadowObservation:
    return ShadowObservation(
        run_id=str(obj.get("run_id") or ""),
        pr=_coerce_pr(obj.get("pr", obj.get("pr_number", 0))),
        head_sha=str(obj.get("head_sha") or ""),
        obligation=str(obj.get("obligation") or ""),
        verifier_version=str(obj.get("verifier_version") or obj.get("evaluator_version") or DEFAULT_VERIFIER_VERSION),
        legacy_verdict=_coerce_verdict(obj.get("legacy_verdict")),
        advisory_verdict=_coerce_verdict(obj.get("advisory_verdict")),
        reason=str(obj.get("reason") or ""),
        artifact_url=str(obj.get("artifact_url") or ""),
        observed_at=str(obj.get("observed_at") or default_observed_at),
    )


def _json_objects(text: str) -> Iterable[Any]:
    """Yield outermost JSON objects or arrays embedded in a log."""

    decoder = json.decoder.JSONDecoder()
    index = 0
    length = len(text)
    while index < length:
        if text[index] not in "[{":
            index += 1
            continue
        try:
            value, end = decoder.raw_decode(text, index)
        except json.JSONDecodeError:
            index += 1
            continue
        yield value
        index = max(end, index + 1)


def _legacy_results(text: str) -> dict[str, bool]:
    results: dict[str, bool] = {}
    for obligation, pattern in LEGACY_RESULT_RE.items():
        match = pattern.search(text)
        if match is not None:
            results[obligation] = match.group("result") == "success"
    return results


def _failure_reasons(shadow: Mapping[str, Any]) -> list[str]:
    reasons: list[str] = []
    evidence_error = shadow.get("evidence_error")
    if evidence_error:
        reasons.append(f"missing-evidence: {evidence_error}")
    shadow_error = shadow.get("shadow_error")
    if shadow_error:
        reasons.append(f"error: {shadow_error}")
    decisions = shadow.get("decisions")
    if isinstance(decisions, Mapping):
        for shard_id in sorted(decisions):
            decision = decisions[shard_id]
            if not isinstance(decision, Mapping):
                continue
            failures = decision.get("failures") or []
            if isinstance(failures, list):
                for failure in failures:
                    if not isinstance(failure, Mapping):
                        continue
                    reason = str(failure.get("reason") or "unknown")
                    detail = str(failure.get("detail") or "")
                    suffix = f" ({detail})" if detail else ""
                    reasons.append(f"advisory-failure[{shard_id}]: {reason}{suffix}")
    return reasons


def _cli_shadow_observations(
    obj: Mapping[str, Any],
    *,
    divergences: Sequence[_Divergence],
    matched_divergences: set[int],
    legacy_results: Mapping[str, bool],
    default_observed_at: str,
) -> list[ShadowObservation]:
    run_id = str(obj.get("run_id") or "")
    pr_value = obj.get("pr_number", obj.get("pr", 0))
    try:
        pr = _coerce_pr(pr_value)
    except ValueError:
        pr = 0
    head_sha = str(obj.get("head_sha") or "")
    artifact_url = str(obj.get("artifact_url") or "")
    observed_at = str(obj.get("observed_at") or default_observed_at)
    verifier_version = str(obj.get("verifier_version") or obj.get("evaluator_version") or DEFAULT_VERIFIER_VERSION)
    observations: list[ShadowObservation] = []
    by_digest: dict[str, list[tuple[int, _Divergence]]] = {}
    for index, item in enumerate(divergences):
        by_digest.setdefault(item.digest, []).append((index, item))
    for key in sorted(obj):
        if not key.startswith("shadow_"):
            continue
        shadow = obj[key]
        if not isinstance(shadow, Mapping):
            continue
        obligation = str(shadow.get("obligation") or key[len("shadow_"):])
        digest = str(shadow.get("digest") or "")
        divergence_pairs = by_digest.get(digest) or []
        divergence = divergence_pairs[-1][1] if divergence_pairs else None
        for divergence_index, _item in divergence_pairs:
            matched_divergences.add(divergence_index)
        legacy = divergence.legacy if divergence is not None else legacy_results.get(obligation)
        advisory_value = shadow.get("ok")
        advisory = advisory_value if type(advisory_value) is bool else None
        reasons = _failure_reasons(shadow)
        if not reasons:
            reasons = ["advisory-pass" if advisory is True else "advisory-block" if advisory is False else "error: missing advisory verdict"]
        observations.append(
            ShadowObservation(
                run_id=run_id,
                pr=pr,
                head_sha=head_sha,
                obligation=obligation,
                verifier_version=verifier_version,
                legacy_verdict=legacy,
                advisory_verdict=advisory,
                reason="; ".join(reasons),
                artifact_url=artifact_url,
                observed_at=observed_at,
            )
        )
    return observations


def _explicit_or_cli_observations(
    value: Any,
    *,
    divergences: Sequence[_Divergence],
    matched_divergences: set[int],
    legacy_results: Mapping[str, bool],
    default_observed_at: str,
) -> list[ShadowObservation]:
    observations: list[ShadowObservation] = []
    if isinstance(value, list):
        for item in value:
            observations.extend(
                _explicit_or_cli_observations(
                    item,
                    divergences=divergences,
                    matched_divergences=matched_divergences,
                    legacy_results=legacy_results,
                    default_observed_at=default_observed_at,
                )
            )
        return observations
    if not isinstance(value, Mapping):
        return observations

    nested = value.get("observations")
    if isinstance(nested, list):
        observations.extend(
            _explicit_or_cli_observations(
                nested,
                divergences=divergences,
                matched_divergences=matched_divergences,
                legacy_results=legacy_results,
                default_observed_at=default_observed_at,
            )
        )

    observation_keys = {"run_id", "obligation", "legacy_verdict", "advisory_verdict"}
    if observation_keys <= set(value):
        observations.append(_observation_from_mapping(value, default_observed_at=default_observed_at))

    if any(str(key).startswith("shadow_") for key in value):
        observations.extend(
            _cli_shadow_observations(
                value,
                divergences=divergences,
                matched_divergences=matched_divergences,
                legacy_results=legacy_results,
                default_observed_at=default_observed_at,
            )
        )
    return observations


def _scan_divergences(text: str, *, default_observed_at: str) -> list[_Divergence]:
    parsed_divergences: list[_Divergence] = []
    for line in text.splitlines():
        parsed = parse_divergence_line(line)
        if parsed is not None:
            parsed_divergences.append(
                _Divergence(
                    obligation=str(parsed["obligation"]),
                    legacy=bool(parsed["legacy"]),
                    advisory=bool(parsed["advisory"]),
                    digest=str(parsed["digest"]),
                    observed_at=default_observed_at,
                )
            )
    return parsed_divergences


def _parse_json_observations(
    text: str,
    *,
    divergences: Sequence[_Divergence],
    matched_divergences: set[int],
    legacy_results: Mapping[str, bool],
    default_observed_at: str,
) -> list[ShadowObservation]:
    observations: list[ShadowObservation] = []
    for value in _json_objects(text):
        observations.extend(
            _explicit_or_cli_observations(
                value,
                divergences=divergences,
                matched_divergences=matched_divergences,
                legacy_results=legacy_results,
                default_observed_at=default_observed_at,
            )
        )
    return observations


def _unmatched_divergence_observations(
    divergences: Sequence[_Divergence], matched_divergences: set[int]
) -> list[ShadowObservation]:
    observations: list[ShadowObservation] = []
    for index, divergence in enumerate(divergences):
        if index in matched_divergences:
            continue
        observations.append(
            ShadowObservation(
                run_id="",
                pr=0,
                head_sha="",
                obligation=divergence.obligation,
                verifier_version=DEFAULT_VERIFIER_VERSION,
                legacy_verdict=divergence.legacy,
                advisory_verdict=divergence.advisory,
                reason=f"missing-evidence: unmatched SHADOW-DIVERGENCE digest={divergence.digest}",
                artifact_url="",
                observed_at=divergence.observed_at,
            )
        )
    return observations


def parse_text(text: str, *, default_observed_at: str = "") -> list[ShadowObservation]:
    """Parse all shadow observations embedded in one log or JSON document."""

    divergences = _scan_divergences(text, default_observed_at=default_observed_at)
    matched: set[int] = set()
    observations = _parse_json_observations(
        text,
        divergences=divergences,
        matched_divergences=matched,
        legacy_results=_legacy_results(text),
        default_observed_at=default_observed_at,
    )
    observations.extend(_unmatched_divergence_observations(divergences, matched))
    return observations


def _mtime_iso(path: Path) -> str:
    return datetime.fromtimestamp(path.stat().st_mtime, UTC).replace(microsecond=0).isoformat().replace("+00:00", "Z")


def input_files(inputs: Iterable[Path]) -> list[Path]:
    files: list[Path] = []
    for source in inputs:
        path = Path(source)
        if path.is_dir():
            files.extend(sorted(item for item in path.rglob("*") if item.is_file()))
        elif path.is_file():
            files.append(path)
        else:
            raise FileNotFoundError(f"input does not exist: {path}")
    return files


def load_observations(inputs: Iterable[Path]) -> list[ShadowObservation]:
    """Load observations, correlating stdout/stderr artifacts across one input set."""

    sources: list[tuple[Path, str, str]] = []
    divergences: list[_Divergence] = []
    legacy_results: dict[str, bool] = {}
    for path in input_files(inputs):
        text = path.read_text(encoding="utf-8", errors="replace")
        observed_at = _mtime_iso(path)
        sources.append((path, text, observed_at))
        divergences.extend(_scan_divergences(text, default_observed_at=observed_at))
        legacy_results.update(_legacy_results(text))

    matched: set[int] = set()
    observations: list[ShadowObservation] = []
    for _path, text, observed_at in sources:
        observations.extend(
            _parse_json_observations(
                text,
                divergences=divergences,
                matched_divergences=matched,
                legacy_results=legacy_results,
                default_observed_at=observed_at,
            )
        )
    observations.extend(_unmatched_divergence_observations(divergences, matched))
    return observations


def _dedupe_score(observation: ShadowObservation) -> tuple[int, str]:
    score = 0
    for present in (
        observation.run_id,
        observation.pr > 0,
        observation.head_sha,
        observation.artifact_url,
        observation.observed_at,
        observation.legacy_verdict is not None,
        observation.advisory_verdict is not None,
    ):
        score += int(bool(present))
    score -= int(observation.verifier_error()) * 2
    score -= int(observation.missing_evidence())
    return (score, observation.observed_at)


def dedupe_observations(observations: Iterable[ShadowObservation]) -> list[ShadowObservation]:
    """Deduplicate retries by the exact ADR identity tuple."""

    selected: dict[tuple[str, int, str, str, str], ShadowObservation] = {}
    for observation in observations:
        key = observation.identity()
        current = selected.get(key)
        if current is None or _dedupe_score(observation) >= _dedupe_score(current):
            selected[key] = observation
    return sorted(
        selected.values(),
        key=lambda item: (item.observed_at, item.obligation, item.verifier_version, item.run_id, item.pr, item.head_sha),
    )


def load_adjudications(path: Path | None) -> dict[str, list[str]]:
    """Load confirmed-defect IDs keyed by obligation.

    Accepted forms are either ``{"integrated": ["defect-a"]}`` or
    ``{"integrated": {"confirmed_defects": ["defect-a"]}}``. A top-level
    ``"defects"`` wrapper is also accepted.
    """

    if path is None:
        return {}
    raw = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(raw, Mapping):
        raise TypeError("adjudications must be a JSON object")
    section = raw.get("defects", raw)
    if not isinstance(section, Mapping):
        raise TypeError("adjudications defects must be a JSON object")
    result: dict[str, list[str]] = {}
    for obligation, value in section.items():
        if isinstance(value, list):
            ids = value
        elif isinstance(value, Mapping):
            ids = value.get("confirmed_defects", value.get("defects", []))
        else:
            raise TypeError(f"adjudications for {obligation!r} must be a list or object")
        if not isinstance(ids, list) or not all(type(item) is str and item for item in ids):
            raise ValueError(f"confirmed defect IDs for {obligation!r} must be non-empty strings")
        result[str(obligation)] = sorted(set(ids))
    return result


def _run_sort_key(observation: ShadowObservation) -> tuple[str, str, int, str]:
    return (observation.observed_at, observation.run_id, observation.pr, observation.head_sha)


def _consecutive_eligible(observations: Sequence[ShadowObservation]) -> int:
    """Length of the current trailing streak of complete eligible runs.

    An incomplete, errored or sparse observation resets qualification. This is a
    trailing count rather than a historical maximum: a later bad observation
    means the owner is no longer looking at twenty consecutive clean runs.
    """

    current = 0
    for observation in sorted(observations, key=_run_sort_key):
        current = current + 1 if observation.complete() else 0
    return current


def promotion_status(summary: Mapping[str, int], confirmed_defect_ids: Iterable[str]) -> dict[str, Any]:
    """Apply the ADR 0010 phase-2b promotion threshold to one aggregate row."""

    defects = sorted(set(confirmed_defect_ids))
    consecutive = int(summary.get("consecutive_eligible_runs", 0))
    forward_divergences = int(summary.get("legacy_pass_advisory_block", 0))
    reverse_divergences = int(summary.get("legacy_block_advisory_pass", 0))
    errors = int(summary.get("errors", 0))

    # Confirmed defects are owner adjudications that a legacy-pass/advisory-block
    # divergence was a true positive. Without a per-observation mapping in the
    # input contract, unmatched forward divergences are conservatively counted
    # as false blocks.
    false_blocks = max(0, forward_divergences - len(defects))
    unexplained_divergences = reverse_divergences

    reasons: list[str] = []
    if consecutive < PROMOTION_RUN_THRESHOLD:
        reasons.append(
            f"need {PROMOTION_RUN_THRESHOLD} distinct consecutive eligible runs with complete observations "
            f"(have {consecutive})"
        )
    if len(defects) < PROMOTION_DEFECT_THRESHOLD:
        reasons.append(
            f"need {PROMOTION_DEFECT_THRESHOLD} independently confirmed defects (have {len(defects)})"
        )
    if false_blocks:
        reasons.append(f"{false_blocks} false block(s) remain")
    if unexplained_divergences:
        reasons.append(f"{unexplained_divergences} unexplained legacy-block/advisory-pass divergence(s) remain")
    if errors:
        reasons.append(f"{errors} verifier error(s) remain")

    return {
        "status": "observing" if reasons else "eligible_for_owner_approval",
        "reasons": reasons,
        "confirmed_defect_ids": defects,
        "false_blocks": false_blocks,
        "unexplained_divergences": unexplained_divergences,
    }


def aggregate(
    observations: Iterable[ShadowObservation],
    adjudications: Mapping[str, Sequence[str]] | None = None,
) -> list[dict[str, Any]]:
    """Aggregate deduplicated observations per obligation and verifier version."""

    adjudications = adjudications or {}
    grouped: dict[tuple[str, str], list[ShadowObservation]] = {}
    for observation in dedupe_observations(observations):
        if not observation.obligation:
            continue
        grouped.setdefault((observation.obligation, observation.verifier_version), []).append(observation)

    rows: list[dict[str, Any]] = []
    for (obligation, verifier_version), items in sorted(grouped.items()):
        total = len(items)
        eligible = sum(1 for item in items if item.complete())
        agree = sum(
            1
            for item in items
            if item.complete()
            and item.legacy_verdict is not None
            and item.advisory_verdict is not None
            and item.legacy_verdict == item.advisory_verdict
        )
        forward = sum(
            1 for item in items if item.legacy_verdict is True and item.advisory_verdict is False
        )
        reverse = sum(
            1 for item in items if item.legacy_verdict is False and item.advisory_verdict is True
        )
        errors = sum(1 for item in items if item.verifier_error())
        missing = sum(1 for item in items if item.missing_evidence())
        row: dict[str, Any] = {
            "obligation": obligation,
            "verifier_version": verifier_version,
            "distinct_runs": total,
            "distinct_eligible_runs": eligible,
            "consecutive_eligible_runs": _consecutive_eligible(items),
            "coverage": (eligible / total) if total else 0.0,
            "agree_count": agree,
            "legacy_pass_advisory_block": forward,
            "legacy_block_advisory_pass": reverse,
            "errors": errors,
            "missing_evidence": missing,
        }
        row["promotion"] = promotion_status(row, adjudications.get(obligation, []))
        rows.append(row)
    return rows


def _markdown_cell(value: Any) -> str:
    return str(value).replace("|", "\\|").replace("\n", " ")


def render_markdown(table: Sequence[Mapping[str, Any]]) -> str:
    """Render the per-check promotion table for posting on issue #22."""

    lines = [
        "## Autoloop shadow verification report",
        "",
        "Evidence for issue #22 phase-2b promotion review.",
        "",
        "| Obligation | Verifier version | Eligible runs | Consecutive | Coverage | Agree | Legacy pass / advisory block | Legacy block / advisory pass | Errors | Missing evidence | Confirmed defects | Promotion | Reasons |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---|",
    ]
    for row in table:
        promotion = row.get("promotion") if isinstance(row.get("promotion"), Mapping) else {}
        reasons = "; ".join(str(item) for item in promotion.get("reasons", [])) or "none"
        defects = len(promotion.get("confirmed_defect_ids", []))
        coverage = float(row.get("coverage", 0.0)) * 100
        values = [
            row.get("obligation", ""),
            row.get("verifier_version", ""),
            row.get("distinct_eligible_runs", 0),
            row.get("consecutive_eligible_runs", 0),
            f"{coverage:.1f}%",
            row.get("agree_count", 0),
            row.get("legacy_pass_advisory_block", 0),
            row.get("legacy_block_advisory_pass", 0),
            row.get("errors", 0),
            row.get("missing_evidence", 0),
            defects,
            promotion.get("status", "observing"),
            reasons,
        ]
        lines.append("| " + " | ".join(_markdown_cell(value) for value in values) + " |")
    if not table:
        lines.append("| _none_ |  | 0 | 0 | 0.0% | 0 | 0 | 0 | 0 | 0 | 0 | observing | no observations parsed |")
    return "\n".join(lines) + "\n"


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", nargs="+", required=True, type=Path, help="Artifact directory or log/JSON files")
    parser.add_argument("--adjudications", type=Path, help="JSON confirmed-defect IDs keyed by obligation")
    parser.add_argument("--markdown", action="store_true", help="Render the issue #22 Markdown table")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        observations = load_observations(args.input)
        adjudications = load_adjudications(args.adjudications)
        table = aggregate(observations, adjudications)
    except (OSError, TypeError, ValueError, json.JSONDecodeError) as exc:
        print(f"shadow_report: {exc}", file=sys.stderr)
        return 2
    if args.markdown:
        print(render_markdown(table), end="")
    else:
        print(json.dumps({"table": table}, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
