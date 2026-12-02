# Kernel runtime and evidence

## Offline workers

`verify run` can overlap law execution with canary verification for the built-in offline packs when the process reports more than one CPU. The ERPNext pack qualifies at edit tier with no bench site configured. Candidate packs, custom packs, live runs, and invocations with an explicit budget or timeout use serial scheduling. Each worker still runs in its own process. Eligible workers use private temporary Hypothesis storage and disable bytecode writes so concurrent workers cannot share a partially written cache. `--serial` changes the scheduling and keeps the same worker isolation.

The launcher resolves a Git commit before starting workers. It reads committed fixtures and the built-in canary case/law inventory from that commit. The canary worker still executes the pack, and its matrix must contain exactly the declared cells. Every built-in cell must complete with `killed` or `survived`, and each case must have at least one kill. When developing a built-in canary, commit its descriptor in the test checkout before running the launcher. The inventory binds the expected case and law identities. The judge manifest describes checkout contents observed before launch. Workers import from that checkout, which must stay stable during the run. [Launcher](../../tools/verify/launcher.py)

Compare scheduling on the same checkout and fixed seed. For example, repeat each command in alternating order and report wall times and verdict contents with duration fields excluded.

```sh
python -B tools/verify run --pack verify.packs.erpnext --tier edit --seed 0 --json parallel.json
python -B tools/verify run --pack verify.packs.erpnext --tier edit --seed 0 --serial --json serial.json
```
