"""Build or recheck a lesson's archived law witness in a separate process."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import subprocess
import sys
from pathlib import Path

DISCOVERY_SEED = 0


def _sha256(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()).hexdigest()


def _source(repo, ref):
    """Load an old pack's canary or a portable project's committed canary."""
    from verify.kernel.canaries import Canary, corpus_from_pack

    path = repo / ref
    if (repo / ".embryo" / "verify.toml").is_file():
        from verify.launcher import committed_canaries
        from verify.project import load_project

        project = load_project(repo / ".embryo" / "verify.toml")
        packs = [name for name, descriptor in project.packs.items() if ref.parent.as_posix() == descriptor.canaries]
        if len(packs) != 1:
            raise ValueError("canary path must belong to exactly one configured pack")
        (pack,) = packs
        spec = importlib.util.find_spec(pack)
        if spec is None or spec.origin is None or Path(spec.origin).resolve() != project.root / project.pack(pack).source:
            raise ValueError(f"pack {pack!r} did not resolve to its declared project source")
        raw = subprocess.check_output(
            ["git", "--no-replace-objects", "show", f"{project.commit}:{ref.as_posix()}"], cwd=repo, timeout=10,
        )
        commit = project.commit
        corpus = committed_canaries(project, pack)
    else:
        pack = f"verify.packs.{ref.parts[3]}"
        raw = path.read_bytes()
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True, timeout=10).strip()
        corpus = corpus_from_pack(pack)
    canary = Canary(**json.loads(raw))
    if canary not in corpus.canaries():
        raise ValueError("referenced canary does not match the registered pack corpus")
    return pack, canary, commit, hashlib.sha256(raw).hexdigest()


def _check_witness(witness, source, registry, canary):
    from verify.kernel.fixtures import case_id_for

    if not isinstance(witness, dict) or set(witness) != {"schema", "source", "seed", "cases", "sha256"}:
        raise ValueError("invalid archived law witness")
    body = {key: value for key, value in witness.items() if key != "sha256"}
    if witness["schema"] != 1 or witness["sha256"] != _sha256(body) or witness["seed"] != DISCOVERY_SEED:
        raise ValueError("invalid archived law witness digest or version")
    recorded_source = witness["source"]
    if any(recorded_source.get(key) != value for key, value in source.items() if key != "commit"):
        raise ValueError("archived canary source changed")
    cases = witness["cases"]
    if [case["law"] for case in cases] != list(canary.law_ids):
        raise ValueError("archived witness law roster changed")
    for case in cases:
        spec = registry.get(case["law"])
        if spec.world != case["clean_world"] or case_id_for(spec.id, case["drawn"], encoded=True) != case["case_id"]:
            raise ValueError(f"archived case identity changed for {spec.id}")
    return {case["law"]: case for case in cases}


def _generation(spec, world, seed):
    from hypothesis import Phase
    from verify.kernel.model import Tier
    from verify.kernel.runner import run_law

    return run_law(spec, world, tier=Tier.EDIT, seed=seed, phases=(Phase.generate,))


def _exact_case(spec, clean, defective, case):
    from verify.kernel.fixtures import Fixture
    from verify.kernel.runner import replay_law_case

    fixture = Fixture(case["case_id"], spec.id, spec.version, tuple(case["drawn"]))
    red, red_detail = replay_law_case(spec, defective, fixture)
    green, green_detail = replay_law_case(spec, clean, fixture)
    result = {"defective": red.value, "control": green.value}
    if red_detail or green_detail:
        result["detail"] = red_detail or green_detail
    return result


def check(repo, ref, witness, probe_seed):
    from verify.kernel.fixtures import case_id_for
    from verify.kernel.model import Outcome
    from verify.kernel.registry import Registry

    pack, canary, commit, digest = _source(repo, ref)
    registry = Registry()
    registry.load_pack(pack)
    source = {"ref": ref.as_posix(), "commit": commit, "sha256": digest, "pack": pack, "canary": canary.case_id}
    archived = _check_witness(witness, source, registry, canary) if witness is not None else {}
    defective = registry.world(canary.world)
    cases, checks = [], {}
    proven = True
    probe_passed = True
    for law_id in canary.law_ids:
        spec = registry.get(law_id)
        if spec.world is None or spec.world == canary.world:
            raise ValueError(f"law {law_id} needs a clean world distinct from the canary world")
        clean = registry.world(spec.world)
        control = _generation(spec, clean, DISCOVERY_SEED).outcome
        row = {"control": control.value}
        checks[law_id] = row
        case = archived.get(law_id)
        if case is None:
            red = _generation(spec, defective, DISCOVERY_SEED)
            row["defective"] = "killed" if red.outcome is Outcome.FAIL else red.outcome.value
            if red.outcome is Outcome.FAIL and red.counterexample is not None:
                drawn = json.loads(red.counterexample)
                case = {
                    "law": law_id,
                    "version": spec.version,
                    "clean_world": spec.world,
                    "case_id": case_id_for(law_id, drawn, encoded=True),
                    "drawn": drawn,
                }
        if case is not None:
            cases.append(case)
            row["replay"] = _exact_case(spec, clean, defective, case)
        if control is not Outcome.PASS or row.get("replay") != {"defective": "fail", "control": "pass"}:
            proven = False
        if probe_seed is not None:
            red = _generation(spec, defective, probe_seed).outcome
            green = _generation(spec, clean, probe_seed).outcome
            row["probe"] = {"defective": red.value, "control": green.value}
            probe_passed &= red is Outcome.FAIL and green is Outcome.PASS

    result = {
        "status": "proven" if proven else "active",
        "detail": (
            f"{canary.case_id}: each law passed clean sampling and replayed the same case on both worlds"
            if proven else f"{canary.case_id}: evidence did not pass for every law: {checks}"
        ),
        "checks": checks,
        "source_commit": commit,
    }
    if proven and witness is None:
        body = {"schema": 1, "source": source, "seed": DISCOVERY_SEED, "cases": cases}
        witness = {**body, "sha256": _sha256(body)}
    if witness is not None:
        result["witness"] = witness
    if probe_seed is not None:
        result["probe"] = {"seed": probe_seed, "passed": probe_passed}
    return result


def main():
    repo, ref = (Path(arg) for arg in sys.argv[1:])
    tools = Path(__file__).resolve().parents[1]
    portable = (repo / ".embryo" / "verify.toml").is_file()
    sys.path.insert(0, str(tools if portable else repo / "tools"))
    if portable:
        sys.path.insert(1, str(repo))
    request = json.load(sys.stdin)
    result = check(repo, ref, request["witness"], request["probe_seed"])
    print(json.dumps(result, sort_keys=True, allow_nan=False))


if __name__ == "__main__":
    main()
