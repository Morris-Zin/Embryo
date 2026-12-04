# Kernel runtime and evidence

## Offline workers

`verify run` can overlap law execution with canary verification for the built-in offline packs when the process reports more than one CPU. The ERPNext pack qualifies at edit tier with no bench site configured. Candidate packs, custom packs, live runs, and invocations with an explicit budget or timeout use serial scheduling. Each worker still runs in its own process. Eligible workers use private temporary Hypothesis storage and disable bytecode writes so concurrent workers cannot share a partially written cache. `--serial` changes the scheduling and keeps the same worker isolation.

The launcher resolves a Git commit before starting workers. It reads committed fixtures and the built-in canary case/law inventory from that commit. The canary worker still executes the pack, and its matrix must contain exactly the declared cells. Every built-in cell must complete with `killed` or `survived`, and each case must have at least one kill. When developing a built-in canary, commit its descriptor in the test checkout before running the launcher. The inventory binds the expected case and law identities. The judge manifest describes checkout contents observed before launch. Workers import from that checkout, which must stay stable during the run. [Launcher](../../tools/verify/launcher.py)

Compare scheduling on the same checkout and fixed seed. For example, repeat each command in alternating order and report wall times and verdict contents with duration fields excluded.

```sh
python -B tools/verify run --pack verify.packs.erpnext --tier edit --seed 0 --json parallel.json
python -B tools/verify run --pack verify.packs.erpnext --tier edit --seed 0 --serial --json serial.json
```

## Bounded verdict reference

The four `kernel.aggregate_*` laws enumerate their bounded decision cases once per run. The reference checks exit precedence, terminal rows, required law IDs, and binding metadata. It crosses the three decision classes of two required laws and one candidate with the presence or absence of a kernel error. It also checks each terminal outcome and representative missing, duplicate, and reused rows on their own. Existing single-draw fixtures still replay. These checks cover a small state space. They rely on the typed worker interface and do not exercise every possible evidence record or process interleaving. [Reference law](../../tools/verify/packs/kernelself/laws/aggregate_fail_closed.py) · [Regression tests](../../tools/verify/tests/test_kernelself.py)

The binding regression uses a world that returns the correct kernel error verdict but drops `parent_pins` on that path. The old law accepted it. The new law checks the binding separately from the exit code and fails on the missing pins. The first bounded implementation also detected four of six independently selected fault families that all escaped the original laws. Dedicated regressions now retain the other two families. [Sealed fault comparison](experiments/README.md#kernel-verdict-aggregation)
