---- MODULE DeferredSeries ----
EXTENDS Naturals, FiniteSets

CONSTANTS Requests, Nobody, ComparePrediction, AllowEarlyEffect
VARIABLES counter, owner, state, prediction, committed, visible
vars == <<counter, owner, state, prediction, committed, visible>>

Init ==
    /\ counter = 0
    /\ owner = Nobody
    /\ state = [r \in Requests |-> "new"]
    /\ prediction = [r \in Requests |-> 0]
    /\ committed = [r \in Requests |-> 0]
    /\ visible = {}

Prepare(r) ==
    /\ state[r] = "new"
    /\ prediction' = [prediction EXCEPT ![r] = counter + 1]
    /\ state' = [state EXCEPT ![r] = "validated"]
    /\ UNCHANGED <<counter, owner, committed, visible>>

Fence(r) ==
    /\ owner = Nobody
    /\ state[r] = "validated"
    /\ (~ComparePrediction \/ prediction[r] = counter + 1)
    /\ owner' = r
    /\ state' = [state EXCEPT ![r] = "ready"]
    /\ UNCHANGED <<counter, prediction, committed, visible>>

WriteDuringValidation(r) ==
    /\ state[r] = "validated"
    /\ IF AllowEarlyEffect
       THEN /\ visible' = visible \cup {r}
            /\ state' = state
       ELSE /\ visible' = visible
            /\ state' = [state EXCEPT ![r] = "native"]
    /\ UNCHANGED <<counter, owner, prediction, committed>>

Conflict(r) ==
    /\ state[r] = "validated"
    /\ owner = Nobody
    /\ prediction[r] # counter + 1
    /\ state' = [state EXCEPT ![r] = "native"]
    /\ UNCHANGED <<counter, owner, prediction, committed, visible>>

StartNative(r) ==
    /\ state[r] = "native"
    /\ owner = Nobody
    /\ prediction' = [prediction EXCEPT ![r] = counter + 1]
    /\ owner' = r
    /\ state' = [state EXCEPT ![r] = "ready"]
    /\ UNCHANGED <<counter, committed, visible>>

Commit(r) ==
    /\ owner = r
    /\ state[r] = "ready"
    /\ counter' = counter + 1
    /\ committed' = [committed EXCEPT ![r] = prediction[r]]
    /\ visible' = visible \cup {r}
    /\ state' = [state EXCEPT ![r] = "committed"]
    /\ owner' = Nobody
    /\ UNCHANGED prediction

Abort(r) ==
    /\ state[r] \in {"validated", "ready"}
    /\ state' = [state EXCEPT ![r] = "aborted"]
    /\ owner' = IF owner = r THEN Nobody ELSE owner
    /\ UNCHANGED <<counter, prediction, committed, visible>>

Next == \E r \in Requests :
    Prepare(r) \/ Fence(r) \/ Conflict(r) \/ WriteDuringValidation(r)
    \/ StartNative(r) \/ Commit(r) \/ Abort(r)

Spec == Init /\ [][Next]_vars

GaplessSeries == {committed[r] : r \in visible} = 1..counter
OneNumberPerCommit == Cardinality(visible) = counter
NoEarlyEffect == visible = {r \in Requests : state[r] = "committed"}
====
