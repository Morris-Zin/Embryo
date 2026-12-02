# Use Autoloop and the verification kernel in another repository

Install `embryo-assurance` from a pinned Embryo checkout or its wheel. The installation provides `embryo-verify` and `autoloop`. The target application can use any language. Its Git repository owns the checks, oracles, fixtures, canaries, and Autoloop policy. Python supplies the verification adapter.

```sh
python -m venv /path/to/assurance-venv
/path/to/assurance-venv/bin/pip install /path/to/pinned/embryo-checkout
/path/to/assurance-venv/bin/python /path/to/pinned/embryo-checkout/examples/portable-assurance/demo.py
```

The example creates an unrelated Git repository on a branch called `delivery`. Its shell program compares half-open intervals. A fault that changes `<` to `<=` passes its ordinary tests. A bounded reference law compares every ordered pair of intervals in a small integer domain against set intersection. It rejects the fault, as does Autoloop. The repaired commit passes. Pass `--output PATH` to retain the example repository and verdicts in a new directory. [Example files](../../examples/portable-assurance/)

## Configure the verifier

Commit a project descriptor such as `.embryo/verify.toml`.

```toml
schema_version = 1
inventory = ["checks.py"]
fixtures = ".embryo/fixtures"

[packs."checks"]
all_tiers = ["overlap.half_open"]
canaries = ".embryo/canaries"
```

Each pack is a Python module in the project that exports `register(registry)`. It registers worlds and laws with the public `verify.kernel` classes. Declare all judge-owned sources and data the pack depends on in `inventory`, including helper modules. Use `edit`, `pr`, and `nightly` to add tier-specific required law IDs. Commit the descriptor, fixture data, and canary catalog. Each canary JSON record names its case ID, observed law IDs, faulty world, and description. The example pack uses a subprocess world and an independent reference predicate written in Python. [Example pack and descriptors](../../examples/portable-assurance/repo/)

```sh
PROJECT=/path/to/target/.embryo/verify.toml
embryo-verify --project "$PROJECT" manifest
embryo-verify --project "$PROJECT" run --tier edit --json /tmp/target-verdict.json
embryo-verify --project "$PROJECT" report --verdict /tmp/target-verdict.json
```

To require a reviewed judge, use `--manifest-digest` with the digest recorded from that judge. The digest binds the installed verifier and declared policy scope. Record the tested application commit or tree alongside the verdict. App-only changes keep the judge digest stable. Run from a stable checkout and isolate candidate execution whenever the application code is untrusted.

## Configure Autoloop

Commit `.autoloop/config.json` with the default branch, trusted owners, critical policy globs, and a driver path.

```json
{
  "schema_version": 1,
  "default_branch": "delivery",
  "trusted_owners": ["your-github-login"],
  "critical_policy_globs": [".autoloop/**", ".embryo/**", "checks.py", "test_overlap.py"],
  "verification": {"driver": ".autoloop/checks.py"}
}
```

The driver exposes `check(worktree, timings)`. Make check failures raise an exception, for example by calling `subprocess.run(..., check=True)`. The driver can run the target language's tests and the installed verifier. Declare additional trusted driver files in `verification.tooling_paths`. Autoloop reads them from the run's base commit. Include the target test and judge paths in `critical_policy_globs` so ordinary implementation shards cannot replace their own checks. [Example driver](../../examples/portable-assurance/repo/.autoloop/checks.py)

Use `autoloop --repo /path/to/target` with the normal `init`, `complete-grill`, `lock`, `start-shard`, and `check` commands. Declare the change paths and explicit shard checks in the run contract. Ignore local runtime directories `.autoloop/trusted-contracts/` and `.autoloop/tmp/`. A local check runs the driver's code against the selected worktree. A policy digest or a passing local check describes that run and its evidence. Apply the target repository's own review, isolation, and merge gates for hosted execution.

The optional GitHub template defines read-only authorization jobs and separate candidate execution jobs for public, same-repository PRs. Deploy it from trusted policy and give it a hash-pinned wheel lock. Local adoption works with Git repositories at other hosts and with private repositories. [GitHub deployment instructions](../../tools/autoloop/portable/github/README.md)

## Keep a failure reproducible across runs

Use `record-lesson` to capture the failure and its source run. `consolidate-lessons --plan` proposes related records for review. `consolidate-lessons --apply` preserves the evidence from each source. Attach a property or differential guard to a committed canary.

```sh
autoloop --repo /path/to/target guard-attach --lesson "$LESSON_ID" \
  --type property_law --ref .embryo/canaries/touching-intervals.json --run
autoloop --repo /path/to/target guard-verify --lesson "$LESSON_ID" --run
```

A proven law guard must reproduce the recorded counterexample on its faulty world and pass the same witness on its healthy world. `guard-verify --run` reopens the lesson when a proof changes, disappears, or cannot be reproduced. If an older lesson predates archived witnesses, review the canary and use `guard-attach --run` to establish its first exact observation. Use `init --paths src/overlap.sh` to retrieve the lesson for the next run. Extra seed probes study sensitivity to search choices. Independent held-out faults still need their own source and evaluation.
