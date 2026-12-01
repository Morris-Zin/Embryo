---- MODULE PackingBundleRead ----
EXTENDS Naturals

CONSTANTS Invalidate, MatchIdentity
VARIABLES committed, view, cache, exact, epoch, cachedEpoch
vars == <<committed, view, cache, exact, epoch, cachedEpoch>>

Init ==
    /\ committed = FALSE
    /\ view = FALSE
    /\ cache = "empty"
    /\ exact = TRUE
    /\ epoch = 0
    /\ cachedEpoch = 0

Prefetch ==
    /\ cache = "empty"
    /\ cache' = IF view THEN "present" ELSE "absent"
    /\ cachedEpoch' = epoch
    /\ UNCHANGED <<committed, view, exact, epoch>>

ExternalEdit ==
    /\ committed' = ~committed
    /\ UNCHANGED <<view, cache, exact, epoch, cachedEpoch>>

Advance(nextView) ==
    /\ epoch < 2
    /\ view' = nextView
    /\ epoch' = epoch + 1
    /\ UNCHANGED <<committed, cache, exact, cachedEpoch>>

OtherItem ==
    /\ exact' = ~exact
    /\ UNCHANGED <<committed, view, cache, epoch, cachedEpoch>>

Next == Prefetch \/ ExternalEdit \/ Advance(committed) \/ Advance(~view) \/ OtherItem
Spec == Init /\ [][Next]_vars

UsesAbsence ==
    /\ cache = "absent"
    /\ (~Invalidate \/ cachedEpoch = epoch)
    /\ (~MatchIdentity \/ exact)

AbsenceMatchesNative == UsesAbsence => exact /\ ~view
====
