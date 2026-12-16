# Code Proof formal verification environment

Embryo uses Meta's [`facebookresearch/code-proof`](https://github.com/facebookresearch/code-proof) as an isolated verification toolchain. The setup is for cloud agents and CI machines only; nothing has to be installed on a developer's local machine, and no application runtime, production dependency, or application logic is changed.

## What is pinned

`tools/code-proof/pins.env` is the reproducibility manifest. It pins:

- code-proof commit `cfc4616452dbd273e2a14286441f40b89d174c9f` (upstream sync of 2026-12-15);
- Lean `leanprover/lean4:v4.35.0` through elan `4.5.0` (archive SHA-256 pinned);
- CPython `3.12.16`, the exact interpreter required by code-proof's Python oracle, built from the SHA-256-pinned source archive;
- Rust `1.98.1`, the exact compiler named by the Rust oracle, in an isolated rustup home;
- Go `1.27.5`, used only for the statement-pinning helper `landrun`;
- comparator commit `e3dcf3083fc53d44b27a4431fabf7d43181583f5`, lean4export commit `5a9a355dc6c5fd82b69058d433e2ae2e8dfbf8fe` (both tagged `v4.35.0`), plus landrun commit `573aa723afb16bb1da2dbe24fc00df46cd0ad13b`.

The upstream `PINS.toml` is also validated for the shipped skill, semantics, proofcert, Breeze snapshot, and component tree hashes. The installed Lean and Rust compiler commit hashes are validated after installation. Lake dependencies use exact revisions from code-proof's `lake-manifest.json`; the setup validates the pinned mathlib and FloatLib revisions and never runs `lake update`.

## Isolation and cache layout

Run once on a fresh cloud agent:

```bash
bash tools/code-proof/setup.sh
```

Everything installable is placed under `CODE_PROOF_HOME` (default `~/.cache/embryo-code-proof`):

- `src/code-proof/` — pinned upstream checkout;
- `elan/` — elan and Lean toolchains;
- `python-3.12.16/` — private pinned CPython;
- `rustup/` and `cargo/` — isolated Rust toolchain;
- `go/` — isolated Go toolchain;
- `pin-tools/` — comparator, lean4export, landrun;
- `leansem-results/` — content-keyed conformance and mutation results;
- `work/` — scratch verification builds;
- `memguard/` — shared memory-admission locks.

This directory is outside Embryo's `pyproject.toml`, Python virtual environments, Cargo workspaces, npm/pnpm dependencies, application binaries, and production images. Sourcing `tools/code-proof/env.sh` changes only the current shell's verification environment.

The host still needs the base POSIX/build tools already normal on a cloud Linux image: `bash`, `curl`, `git`, `jq`, `gcc`, `make`, `tar`, `xz`, `sha256sum`, `flock`, `timeout`, and a Python 3 bootstrap. Cert uses the host `gcc` only as the C preprocessor; its exact version is reported in smoke logs. Upstream does not currently pin a gcc build.

`CODE_PROOF_HOME` can be placed on a larger persistent volume:

```bash
CODE_PROOF_HOME=/persistent/embryo-code-proof bash tools/code-proof/setup.sh
```

Because all mutable toolchains and build products live there, the cache can survive cloud session restarts when the home directory or volume is retained. Lean dependency caches are content-addressed or commit-keyed; deleting them is safe but causes a cold rebuild. The machine-readable [environment cache and warm-smoke receipt](../../benchmarks/code-proof/receipts/environment-cache-smoke.json) records the measurement commands, machine context, cache-state breakdown, and repeated warm-smoke timings.

## Commands

Set up or repair the environment:

```bash
bash tools/code-proof/setup.sh
```

Fast reinstall without refetching the large Lake/mathlib cache or rebuilding statement-pinning tools:

```bash
bash tools/code-proof/setup.sh --skip-lake-cache --skip-pin-tools
```

Run all infrastructure smoke tests:

```bash
bash tools/code-proof/smoke.sh
```

Independently recheck proofs:

```bash
bash tools/code-proof/recheck.sh
bash tools/code-proof/recheck.sh path/to/Verify.lean
bash tools/code-proof/recheck.sh .code-proof/flight
bash tools/code-proof/recheck.sh .code-proof/cert
```

The no-argument recheck validates the pinned installation, re-runs the bundled Breeze kernel proof through `breeze_check.py`, and runs `.code-proof/flight/check.sh` or `.code-proof/cert/check.sh` when those proof projects exist. Project gates are responsible for `lake build`, forbidden-construct scans, axiom checks, kernel replay, statement comparison, and re-extraction where applicable.

## Supported modes and smoke coverage

- **Breeze**: preflight builds the vendored sequential Lean semantics; the shipped `max3-python` proof is rechecked by `breeze_check.py`.
- **Flight/Python**: preflight verifies the exact CPython pin; `langdriver.py` translates a fixture, runs the pinned oracle, runs the Lean interpreter, and compares outcomes.
- **Flight/Rust**: preflight recognizes the Rust frontend and semantics; the pinned Rust compiler compiles the fixture and Lean `RustTests` are built. Upstream currently ships no Rust conformance oracle or differential driver, so there is no end-to-end Rust source-to-Lean semantic equivalence smoke yet.
- **Cert**: preflight validates Linux x86_64, builds the Rust C extractor, then smoke extraction converts a C fixture into CompCert `Csyntax` Lean modules in a scratch copy and builds them.
- **muta-assist**: a deterministic one-mutant Python campaign compares the pinned oracle and Lean semantics. Upstream muta-assist supports C, C++, and Python, not Rust.
- **Statement pinning**: comparator, lean4export, and landrun are built and probed.

Flight and heavy gates use code-proof's memory guard. The setup enables a systemd user instance on Devin-like cloud VMs when passwordless sudo is available; in containers without delegated systemd user cgroups, preflight correctly refuses heavy uncapped runs.

## Limits that matter

Breeze and Flight primarily find bugs. A Breeze theorem covers the agent-authored encoding and its ledger, not the source text directly. A Flight theorem covers the mechanical translation and pinned semantics, backed by testing rather than a complete language specification. Cert can prove absence of undefined behaviour only for C on Linux x86_64 within CompCert `Csem` and the stated trusted base; it does not cover termination, stack overflow, unmodelled concurrency, compiler binaries, or signed-overflow divergence from ISO C.

Rust support is presently limited by upstream: `rs2lhl.py` exists, but it consumes externally produced Charon LLBC JSON; code-proof does not pin or install Charon, and `Languages/Rust/Conformance` has no handwritten corpus, oracle hooks, or differential driver. Python is substantially better supported but remains a deliberately modelled slice, not all of CPython. In this pinned revision the frontend rejects Python type annotations as an unsupported construct, so the fixtures intentionally omit them.

Cert smoke proves that extraction and Lean compilation work. It is not a completed proof of absence for the fixture; real Cert verification remains a days-to-weeks proof activity.

## Proposed GitHub Actions integration

The following is a proposal, not an enabled workflow. It keeps proof verification read-only and uses the pinned script as the single setup path.

```yaml
name: code-proof
on:
  pull_request:
    paths:
      - ".code-proof/**"
      - "tools/code-proof/**"
      - "docs/verification/code-proof/**"
  workflow_dispatch:

permissions:
  contents: read

concurrency:
  group: code-proof-${{ github.ref }}
  cancel-in-progress: true

jobs:
  recheck:
    runs-on: ubuntu-latest
    timeout-minutes: 120
    steps:
      - uses: actions/checkout@v4

      - name: Cache isolated Code Proof environment
        uses: actions/cache@v4
        with:
          path: ~/.cache/embryo-code-proof
          key: code-proof-${{ runner.os }}-${{ hashFiles('tools/code-proof/pins.env') }}
          restore-keys: code-proof-${{ runner.os }}-

      - name: Enable systemd user cgroup scopes
        run: |
          sudo loginctl enable-linger "$(id -un)" || true
          sudo systemctl start "user@$(id -u).service" || true
          echo "XDG_RUNTIME_DIR=/run/user/$(id -u)" >> "$GITHUB_ENV"

      - name: Install pinned verification environment
        run: bash tools/code-proof/setup.sh

      - name: Smoke infrastructure
        run: bash tools/code-proof/smoke.sh

      - name: Independently recheck proofs
        run: bash tools/code-proof/recheck.sh
```

Before enabling it, measure cache size and runtime on a pull request. The cache can be large after the first mathlib/FloatLib build; if it exceeds the repository's cache budget, cache only the toolchains and let `lake exe cache get` refill exact-manifest Lean caches, or move the job to a self-hosted runner with a persistent `CODE_PROOF_HOME`. Proof-producing lanes should remain separate from proof-rechecking CI: CI receives committed proof files and independently reruns their gates rather than trusting artifacts produced by an agent.
