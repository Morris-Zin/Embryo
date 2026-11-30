---- MODULE ProjectionWorkerScope ----
EXTENDS FiniteSets
CONSTANTS Workers, ShareHook
VARIABLES request, hook, violation
vars == <<request, hook, violation>>

Requests == {"idle", "native", "projected"}
HookSlot(w) == IF ShareHook THEN CHOOSE worker \in Workers : TRUE ELSE w

Init ==
    /\ request = [w \in Workers |-> "idle"]
    /\ hook = [w \in Workers |-> {}]
    /\ violation = FALSE

Begin(w, kind) ==
    /\ request[w] = "idle"
    /\ kind \in Requests \ {"idle"}
    /\ request' = [request EXCEPT ![w] = kind]
    /\ hook' = IF kind = "projected" THEN [hook EXCEPT ![HookSlot(w)] = @ \cup {w}] ELSE hook
    /\ UNCHANGED violation

Post(w) ==
    /\ request[w] # "idle"
    /\ violation' = (violation \/
        (hook[HookSlot(w)] # (IF request[w] = "projected" THEN {w} ELSE {})))
    /\ UNCHANGED <<request, hook>>

Finish(w) ==
    /\ request[w] # "idle"
    /\ request' = [request EXCEPT ![w] = "idle"]
    /\ hook' = [hook EXCEPT ![HookSlot(w)] = @ \ {w}]
    /\ UNCHANGED violation

Next == \E w \in Workers :
    (\E kind \in Requests : Begin(w, kind)) \/ Post(w) \/ Finish(w)

Spec == Init /\ [][Next]_vars
RequestOwnsPostingHook == ~violation
====
