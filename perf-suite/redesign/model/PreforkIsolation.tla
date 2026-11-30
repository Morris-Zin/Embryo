------------------------- MODULE PreforkIsolation -------------------------
EXTENDS Naturals, TLC

CONSTANTS Workers, Requests, None, Parent, InheritSiteState
ASSUME /\ Workers # {}
       /\ Requests # {}
       /\ None \notin (Workers \cup Requests \cup {Parent})
       /\ Parent \notin Workers

VARIABLES state, dbOwner, cacheOwner, request
vars == <<state, dbOwner, cacheOwner, request>>

Init ==
    /\ state = [w \in Workers |-> "stopped"]
    /\ dbOwner = [w \in Workers |-> None]
    /\ cacheOwner = [w \in Workers |-> None]
    /\ request = [w \in Workers |-> None]

Fork(w) ==
    /\ state[w] = "stopped"
    /\ state' = [state EXCEPT ![w] = "forked"]
    /\ dbOwner' = [dbOwner EXCEPT ![w] = IF InheritSiteState THEN Parent ELSE None]
    /\ cacheOwner' = [cacheOwner EXCEPT ![w] = IF InheritSiteState THEN Parent ELSE None]
    /\ UNCHANGED request

InitializeSite(w) ==
    /\ state[w] = "forked"
    /\ state' = [state EXCEPT ![w] = "ready"]
    /\ dbOwner' = [dbOwner EXCEPT ![w] = IF @ = None THEN w ELSE @]
    /\ cacheOwner' = [cacheOwner EXCEPT ![w] = IF @ = None THEN w ELSE @]
    /\ UNCHANGED request

Begin(w, req) ==
    /\ state[w] = "ready"
    /\ state' = [state EXCEPT ![w] = "busy"]
    /\ request' = [request EXCEPT ![w] = req]
    /\ UNCHANGED <<dbOwner, cacheOwner>>

Finish(w) ==
    /\ state[w] = "busy"
    /\ state' = [state EXCEPT ![w] = "ready"]
    /\ request' = [request EXCEPT ![w] = None]
    /\ UNCHANGED <<dbOwner, cacheOwner>>

Exit(w) ==
    /\ state[w] # "stopped"
    /\ state' = [state EXCEPT ![w] = "stopped"]
    /\ dbOwner' = [dbOwner EXCEPT ![w] = None]
    /\ cacheOwner' = [cacheOwner EXCEPT ![w] = None]
    /\ request' = [request EXCEPT ![w] = None]

Next ==
    \E w \in Workers :
        Fork(w) \/ InitializeSite(w) \/ Finish(w) \/ Exit(w)
        \/ (\E req \in Requests : Begin(w, req))

TypeOK ==
    /\ state \in [Workers -> {"stopped", "forked", "ready", "busy"}]
    /\ dbOwner \in [Workers -> Workers \cup {Parent, None}]
    /\ cacheOwner \in [Workers -> Workers \cup {Parent, None}]
    /\ request \in [Workers -> Requests \cup {None}]

WorkerOwnsSiteState ==
    \A w \in Workers :
        IF state[w] \in {"ready", "busy"}
        THEN /\ dbOwner[w] = w
             /\ cacheOwner[w] = w
        ELSE /\ dbOwner[w] = None
             /\ cacheOwner[w] = None

RequestStateIsScoped ==
    \A w \in Workers : (request[w] # None) <=> (state[w] = "busy")

Spec == Init /\ [][Next]_vars
=============================================================================
