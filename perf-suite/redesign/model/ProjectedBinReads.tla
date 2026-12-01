---- MODULE ProjectedBinReads ----
EXTENDS Integers

CONSTANTS ReuseStale, AcceptAlias, FallbackAfterStage

Values == 0..1
Keys == {"exact", "alias"}
Empty == -1

VARIABLES phase, dbValue, cached, observed, expected, discarded
vars == <<phase, dbValue, cached, observed, expected, discarded>>

Init ==
    /\ phase = "ready"
    /\ dbValue = 0
    /\ cached = Empty
    /\ observed = Empty
    /\ expected = Empty
    /\ discarded = FALSE

Stage ==
    /\ phase = "ready"
    /\ phase' = "staged"
    /\ cached' = dbValue
    /\ UNCHANGED <<dbValue, observed, expected, discarded>>

Write ==
    /\ phase = "staged"
    /\ dbValue' \in Values
    /\ cached' = IF ReuseStale THEN cached ELSE Empty
    /\ UNCHANGED <<phase, observed, expected, discarded>>

NativeValue(key) == IF key = "exact" THEN dbValue ELSE 1 - dbValue

Read(key) ==
    /\ phase = "staged"
    /\ phase' = "checked"
    /\ expected' = NativeValue(key)
    /\ observed' =
        IF cached # Empty /\ (key = "exact" \/ AcceptAlias)
        THEN cached ELSE NativeValue(key)
    /\ UNCHANGED <<dbValue, cached, discarded>>

Abort ==
    /\ phase \in {"staged", "checked"}
    /\ phase' = IF FallbackAfterStage THEN "nativeReplay" ELSE "rolledBack"
    /\ discarded' = ~FallbackAfterStage
    /\ cached' = Empty
    /\ UNCHANGED <<dbValue, observed, expected>>

Commit ==
    /\ phase = "checked"
    /\ phase' = "committed"
    /\ cached' = Empty
    /\ UNCHANGED <<dbValue, observed, expected, discarded>>

Next == Stage \/ Write \/ (\E key \in Keys : Read(key)) \/ Abort \/ Commit
Spec == Init /\ [][Next]_vars

StockReadParity == observed = expected
AtomicFailure == phase \in {"rolledBack", "nativeReplay"} => discarded
NoLeakedSnapshot == phase \in {"rolledBack", "committed"} => cached = Empty
====
