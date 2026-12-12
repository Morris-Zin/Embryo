# Portable GitHub Autoloop gate

This is an opt-in template for public repositories on GitHub.com using GitHub-hosted Linux runners. It accepts PRs from branches in the same repository targeting the current default branch. The workflow definition and the trusted default branch are part of the gate's trust base.

## Install the trusted inputs

1. Publish or obtain the reviewed `embryo-assurance` wheel from a trusted build. Commit `.autoloop/ci-requirements.txt` to the protected default branch. Pin the wheel and every dependency with SHA-256 hashes. The workflow uses a fresh Python 3.12.12 virtual environment and accepts binary wheels only. For a package without a registry release, use a trusted, public artifact URL. For example:

   ```text
   embryo-assurance @ https://packages.example.org/embryo_assurance-0.1.0-py3-none-any.whl --hash=sha256:REPLACE_WITH_VERIFIED_SHA256
   ```

   Add entries for the wheel's transitive dependencies and your driver's tool dependencies, including their hashes. GitHub runners must be able to retrieve every pinned wheel without repository secrets.

2. Configure your owners and checks in `.autoloop/config.json`. Set `verification.driver` to the repo-relative Python file implementing `check(worktree, timings)`. The driver must return `None` on success, raise on failure, and leave the candidate checkout clean. Ship the config, driver, and any trusted driver sources on the protected default branch before enabling the gate. The workflow starts with a fresh runner for each job, so declare the dependencies your driver and frozen shard checks need in the trusted lockfile or pretrusted workflow steps. [Autoloop CLI](../../cli.py)

3. Copy [autoloop-gate.yml](autoloop-gate.yml) and [autoloop-status-retract.yml](autoloop-status-retract.yml) to `.github/workflows/` and land them through a trusted rollout. Require `autoloop-integrity` from this protected workflow for merges. Guard the workflow's execution definition independently of the PR branch, for example with an organization ruleset that selects a workflow from a trusted source. A branch rule that checks a job name alone does not authenticate the definition that emitted the status. Include the workflow, lockfile, config, driver and its trusted sources in policy review rules. The template uses GitHub Actions YAML anchors. [GitHub ruleset workflows](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets#require-workflows-to-pass-before-merging) · [YAML anchors](https://docs.github.com/en/actions/reference/workflows-and-actions/reusing-workflow-configurations#yaml-anchors-and-aliases)

   `autoloop-status-retract.yml` is also the recovery authority. Its `workflow_run` job runs in the base-repository trust context after Autoloop Gate completes, verifies that the trusted `autoloop-integrity` job succeeded for the same evaluated head, rereads the live PR head, and only then writes the success commit status. It never checks out or executes PR-head code. Recovery accepts only the workflow path `.github/workflows/autoloop-gate.yml` with the trusted workflow name `Autoloop Gate`; keep those identifiers unchanged or update the CLI and templates together. This trusted path is mandatory for fork-PR recovery because GitHub downgrades the ordinary `pull_request` workflow token to read-only on forks; without it, a fork finalize can pass while the retraction latch remains red.
Fork `workflow_run` payloads that omit PR association metadata cannot clear the integrity latch; the owner should re-run the gate or re-apply the required labels on the current head.

## Evidence and scope

- The read-only preflight and finalize jobs use the same gate CLI. Both require the event base to equal the current default branch and the event head to equal the current PR head ref. They use the PR base's lockfile and policy. After either ref advances, start a run from a current event.
- Enrolled PRs run the base-owned driver and frozen shard commands in separate jobs with no token permissions or persisted Git credentials. Shard jobs bind checks to the preflight manifest digest and committed tree, and attest only after successful execution and a checkout recheck. Finalize requires the relevant results and consumes artifacts from the same workflow attempt. Rerun all jobs to obtain a new complete attempt.
- Unenrolled PRs receive the CLI's ordinary integrity policy checks. Protect the repository's ordinary test requirements separately. For enrolled PRs, the owner-authenticated frozen contract and safeguard requirements still apply.
- Validation covered local Git ref checks, shell parsing and workflow auditing. GitHub-hosted execution has yet to be exercised. This scope excludes private repos, forks, stacked PRs and merge queues. The portable gate still rejects fork PRs during ref binding; the recovery job remains in parity so a deployment that deliberately relaxes that restriction does not strand fork retraction latches.
