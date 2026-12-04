---- MODULE SteadySeriesReservations ----
EXTENDS Naturals, FiniteSets, TLC

CONSTANT Fault
Slots == {"rate-100", "rate-125"}
States == {"available", "reserved", "failed", "sealed"}

VARIABLES durable, prepared, running, starts, accepted
Vars == <<durable, prepared, running, starts, accepted>>

\* One representative slot at each rate. Durable reservation precedes restore.
Init ==
    /\ durable = [slot \in Slots |-> "available"]
    /\ prepared = {}
    /\ running = {}
    /\ starts = [slot \in Slots |-> 0]
    /\ accepted = FALSE

Begin(slot) ==
    /\ durable[slot] = "available"
    /\ slot \notin (prepared \cup running)
    /\ prepared' = prepared \cup {slot}
    /\ UNCHANGED <<durable, running, starts, accepted>>

Persist(slot) ==
    /\ slot \in prepared
    /\ durable[slot] = "available"
    /\ durable' = [durable EXCEPT ![slot] = "reserved"]
    /\ UNCHANGED <<prepared, running, starts, accepted>>

Start(slot) ==
    /\ slot \in prepared
    /\ durable[slot] = "reserved" \/ Fault = "volatile-reservation"
    /\ starts[slot] < 2
    /\ starts' = [starts EXCEPT ![slot] = @ + 1]
    /\ prepared' = prepared \ {slot}
    /\ running' = running \cup {slot}
    /\ UNCHANGED <<durable, accepted>>

Close(slot, state) ==
    /\ slot \in running
    /\ durable[slot] = "reserved"
    /\ durable' = [durable EXCEPT ![slot] = state]
    /\ running' = running \ {slot}
    /\ UNCHANGED <<prepared, starts, accepted>>

Crash ==
    /\ prepared' = {}
    /\ running' = {}
    /\ UNCHANGED <<durable, starts, accepted>>

RecycleFailure(slot) ==
    /\ Fault = "retry-failed-slot"
    /\ durable[slot] = "failed"
    /\ durable' = [durable EXCEPT ![slot] = "available"]
    /\ UNCHANGED <<prepared, running, starts, accepted>>

Qualify ==
    /\ \A slot \in Slots:
          durable[slot] = "sealed" \/
          (Fault = "count-failure" /\ durable[slot] = "failed")
    /\ accepted' = TRUE
    /\ UNCHANGED <<prepared, durable, running, starts>>

Next ==
    \/ \E slot \in Slots: Begin(slot) \/ Persist(slot) \/ Start(slot)
                         \/ Close(slot, "sealed") \/ Close(slot, "failed")
                         \/ RecycleFailure(slot)
    \/ Crash
    \/ Qualify

Spec == Init /\ [][Next]_Vars
ConsistentState ==
    /\ durable \in [Slots -> States]
    /\ prepared \subseteq Slots
    /\ running \subseteq Slots
    /\ starts \in [Slots -> 0..2]
    /\ accepted \in BOOLEAN

AtMostOneStart == \A slot \in Slots: starts[slot] <= 1
OnlySealedPass == accepted => \A slot \in Slots: durable[slot] = "sealed" /\ starts[slot] = 1
====
