---- MODULE SerialFlagSnapshot ----
EXTENDS Naturals

\* Batch capture from the first native check. Item A is represented by its
\* already observed memo key and item B is the next possible uncached key.
\* Begin with the entire basket proved ordinary. The exact legacy loop has
\* no writes between ordinary rows. Inject writes and rollbacks here to
\* check that future keys still fall back if their source boundary changes.
CONSTANT IgnoreWrites, IgnoreBoundary
VARIABLES visible, writes, generation, captured, nativeMemo, batchMemo
vars == <<visible, writes, generation, captured, nativeMemo, batchMemo>>

Init ==
    /\ visible = 0
    /\ writes = 1
    /\ generation = 0
    /\ captured = FALSE
    /\ nativeMemo = 2
    /\ batchMemo = 2

Capture ==
    /\ ~captured /\ visible = 0 /\ writes = 1 /\ generation = 0 /\ nativeMemo = 2
    /\ captured' = TRUE
    /\ UNCHANGED <<visible, writes, generation, nativeMemo, batchMemo>>

OwnWrite ==
    /\ writes < 2
    /\ visible' = 1 - visible
    /\ writes' = writes + 1
    /\ UNCHANGED <<generation, captured, nativeMemo, batchMemo>>

Rollback ==
    /\ generation < 2
    /\ visible' = 1 - visible
    /\ generation' = generation + 1
    /\ writes' = 1
    /\ UNCHANGED <<captured, nativeMemo, batchMemo>>

ReadB ==
    /\ nativeMemo' = IF nativeMemo = 2 THEN visible ELSE nativeMemo
    /\ batchMemo' = IF batchMemo # 2 THEN batchMemo
                     ELSE IF captured /\ (IgnoreWrites \/ writes = 1)
                                      /\ (IgnoreBoundary \/ generation = 0)
                          THEN 0 ELSE visible
    /\ UNCHANGED <<visible, writes, generation, captured>>

Spec == Init /\ [][Capture \/ OwnWrite \/ Rollback \/ ReadB]_vars
ExactNativeMemo == batchMemo = nativeMemo
====
