---- MODULE LedgerBatchRowLimit ----
EXTENDS FiniteSets, Naturals

CONSTANT GuardRowLimit
VARIABLES coordinates, hits, misses, details, rowLimit, accepted
vars == <<coordinates, hits, misses, details, rowLimit, accepted>>

Rows == 1..3

Init ==
    /\ coordinates \in SUBSET Rows
    /\ hits \in SUBSET coordinates
    /\ misses \in SUBSET Rows
    /\ details \in SUBSET Rows
    /\ hits \cup misses \subseteq details
    /\ rowLimit \in 0..3
    /\ accepted = "pending"

Check ==
    /\ accepted = "pending"
    /\ LET missLimit == rowLimit - Cardinality(coordinates)
           allowed == IF ~GuardRowLimit
                      THEN Cardinality(misses) <= rowLimit
                      ELSE Cardinality(misses) <= missLimit
                           \/ Cardinality(details) <= rowLimit
                           \/ Cardinality(hits \cup misses) <= rowLimit
       IN accepted' = IF allowed THEN "accepted" ELSE "rejected"
    /\ UNCHANGED <<coordinates, hits, misses, details, rowLimit>>

Spec == Init /\ [][Check]_vars
SameLimit == accepted = "pending"
             \/ ((accepted = "accepted") = (Cardinality(hits \cup misses) <= rowLimit))
====
