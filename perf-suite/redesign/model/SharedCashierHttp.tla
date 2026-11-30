---- MODULE SharedCashierHttp ----
EXTENDS FiniteSets, Naturals

CONSTANT SharedListeners
Workers == 1..4
Lanes == 1..3
General == 1
Cashier == 2
CounterRead == 3
Idle == 0
Capacity == [lane \in Lanes |-> IF lane = Cashier THEN 2 ELSE 1]

VARIABLES laneOf, handling
vars == <<laneOf, handling>>

Init ==
    /\ laneOf = [w \in Workers |-> Idle]
    /\ handling = [w \in Workers |-> Idle]

Assigned(lane) == Cardinality({w \in Workers : laneOf[w] = lane})
HasRoom(lane) == Assigned(lane) < Capacity[lane]

Fork(w, lane) ==
    /\ laneOf[w] = Idle
    /\ HasRoom(lane)
    /\ \A earlier \in Lanes : earlier < lane => ~HasRoom(earlier)
    /\ laneOf' = [laneOf EXCEPT ![w] = lane]
    /\ UNCHANGED handling

Exit(w) ==
    /\ laneOf[w] # Idle
    /\ laneOf' = [laneOf EXCEPT ![w] = Idle]
    /\ handling' = [handling EXCEPT ![w] = Idle]

Accept(w, lane) ==
    /\ laneOf[w] # Idle
    /\ handling[w] = Idle
    /\ (SharedListeners \/ laneOf[w] = lane)
    /\ handling' = [handling EXCEPT ![w] = lane]
    /\ UNCHANGED laneOf

Complete(w) ==
    /\ handling[w] # Idle
    /\ handling' = [handling EXCEPT ![w] = Idle]
    /\ UNCHANGED laneOf

Next ==
    \E w \in Workers :
        Exit(w) \/ Complete(w) \/ (\E lane \in Lanes : Fork(w, lane) \/ Accept(w, lane))

Spec == Init /\ [][Next]_vars

DedicatedCapacity ==
    /\ \A lane \in Lanes : Assigned(lane) <= Capacity[lane]
    /\ \A w \in Workers : handling[w] # Idle => handling[w] = laneOf[w]
====
