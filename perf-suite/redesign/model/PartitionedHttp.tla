---- MODULE PartitionedHttp ----
EXTENDS FiniteSets

CONSTANTS Workers, Reader, SharedListeners
Routes == {"read", "write"}
ASSUME Reader \in Workers
Role(w) == IF w = Reader THEN "read" ELSE "write"

VARIABLES bound, handling
vars == <<bound, handling>>
Empty == "idle"

Init ==
    /\ bound = {}
    /\ handling = [w \in Workers |-> Empty]

Fork(w) ==
    /\ w \notin bound
    /\ bound' = bound \cup {w}
    /\ UNCHANGED handling

Exit(w) ==
    /\ w \in bound
    /\ bound' = bound \ {w}
    /\ handling' = [handling EXCEPT ![w] = Empty]

Accept(w, route) ==
    /\ w \in bound
    /\ handling[w] = Empty
    /\ (SharedListeners \/ Role(w) = route)
    /\ handling' = [handling EXCEPT ![w] = route]
    /\ UNCHANGED bound

Complete(w) ==
    /\ handling[w] # Empty
    /\ handling' = [handling EXCEPT ![w] = Empty]
    /\ UNCHANGED bound

Next ==
    \E w \in Workers :
        Fork(w) \/ Exit(w) \/ Complete(w) \/ (\E route \in Routes : Accept(w, route))

Spec == Init /\ [][Next]_vars

DedicatedCapacity ==
    \A w \in Workers : handling[w] # Empty => (w \in bound /\ handling[w] = Role(w))
====
