---- MODULE SerialBatchFlags ----
EXTENDS Naturals

CONSTANTS Invalidate, FallBack
Flags == {"missing", "plain", "tracked"}
VARIABLES row, cached, epoch, cachedEpoch, exact, result
vars == <<row, cached, epoch, cachedEpoch, exact, result>>

Init ==
    /\ row \in Flags
    /\ cached = "unread"
    /\ epoch = 0
    /\ cachedEpoch = 0
    /\ exact \in BOOLEAN
    /\ result = "unchecked"

Prefetch ==
    /\ cached = "unread"
    /\ result = "unchecked"
    /\ cached' = IF exact THEN row ELSE "plain"
    /\ cachedEpoch' = epoch
    /\ UNCHANGED <<row, epoch, exact, result>>

ChangeVisibleRow ==
    /\ result = "unchecked"
    /\ epoch < 2
    /\ row' \in Flags
    /\ epoch' = epoch + 1
    /\ UNCHANGED <<cached, cachedEpoch, exact, result>>

Check ==
    /\ result = "unchecked"
    /\ result' = IF cached = "unread"
                      \/ (Invalidate /\ epoch # cachedEpoch)
                      \/ (FallBack /\ (~exact \/ cached = "missing"))
                 THEN row
                 ELSE IF cached = "missing" THEN "plain" ELSE cached
    /\ UNCHANGED <<row, cached, epoch, cachedEpoch, exact>>

Next == Prefetch \/ ChangeVisibleRow \/ Check
Spec == Init /\ [][Next]_vars
NativeOutcome == result # "unchecked" => result = row
====
