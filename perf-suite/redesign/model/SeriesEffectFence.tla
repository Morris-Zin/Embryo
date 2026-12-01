---- MODULE SeriesEffectFence ----
EXTENDS Naturals, FiniteSets

CONSTANTS Requests, Nobody, FenceBeforeEffect
VARIABLES counter, holder, phase, forecast, number, effects
vars == <<counter, holder, phase, forecast, number, effects>>

Init ==
    /\ counter = 0
    /\ holder = Nobody
    /\ phase = [r \in Requests |-> "new"]
    /\ forecast = [r \in Requests |-> 0]
    /\ number = [r \in Requests |-> 0]
    /\ effects = {}

ReadPrefix(r) ==
    /\ phase[r] = "new"
    /\ phase' = [phase EXCEPT ![r] = "read"]
    /\ forecast' = [forecast EXCEPT ![r] = counter + 1]
    /\ UNCHANGED <<counter, holder, number, effects>>

Fence(r) ==
    /\ phase[r] = "read"
    /\ holder = Nobody
    /\ IF forecast[r] = counter + 1
       THEN /\ holder' = r
            /\ phase' = [phase EXCEPT ![r] = "allocated"]
       ELSE /\ holder' = holder
            /\ phase' = [phase EXCEPT ![r] = "stale"]
    /\ UNCHANGED <<counter, forecast, number, effects>>

NativeEffect(r) ==
    /\ phase[r] \in IF FenceBeforeEffect THEN {"allocated"} ELSE {"read", "allocated"}
    /\ phase' = [phase EXCEPT ![r] = "effect"]
    /\ effects' = effects \cup {r}
    /\ UNCHANGED <<counter, holder, forecast, number>>

Abort(r) ==
    /\ phase[r] \in {"read", "stale", "allocated", "effect"}
    /\ phase' = [phase EXCEPT ![r] = "new"]
    /\ forecast' = [forecast EXCEPT ![r] = 0]
    /\ holder' = IF holder = r THEN Nobody ELSE holder
    /\ effects' = effects \ {r}
    /\ UNCHANGED <<counter, number>>

Commit(r) ==
    /\ holder = r
    /\ phase[r] = "effect"
    /\ counter' = counter + 1
    /\ number' = [number EXCEPT ![r] = forecast[r]]
    /\ holder' = Nobody
    /\ phase' = [phase EXCEPT ![r] = "committed"]
    /\ UNCHANGED <<forecast, effects>>

Next == \E r \in Requests :
    ReadPrefix(r) \/ Fence(r) \/ NativeEffect(r) \/ Abort(r) \/ Commit(r)

Spec == Init /\ [][Next]_vars
EffectFenced == \A r \in effects : r = holder \/ phase[r] = "committed"
Gapless == {number[r] : r \in {q \in Requests : phase[q] = "committed"}} = 1..counter
====
