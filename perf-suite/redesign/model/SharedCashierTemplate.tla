---- MODULE SharedCashierTemplate ----
EXTENDS Naturals

CONSTANTS InheritSession, ReuseBindings, RouteAcrossLanes
Workers == {"cashier", "read"}
Users == {"cashierUser", "manager", "Guest"}
Documents == {"voucherA", "voucherB"}
Empty == "none"

VARIABLES phase, active, cached, seen, optimized
vars == <<phase, active, cached, seen, optimized>>

Init ==
    /\ phase = [w \in Workers |-> "stopped"]
    /\ active = [w \in Workers |-> Empty]
    /\ cached = [w \in Workers |-> Empty]
    /\ seen = [w \in Workers |-> Empty]
    /\ optimized = [w \in Workers |-> FALSE]

Fork(w) ==
    /\ phase[w] = "stopped"
    /\ phase' = [phase EXCEPT ![w] = "idle"]
    /\ cached' = [cached EXCEPT ![w] =
        IF InheritSession THEN <<"cashier", "cashierUser", "voucherA">> ELSE Empty]
    /\ UNCHANGED <<active, seen, optimized>>

Accept(w, lane, user, doc) ==
    /\ phase[w] = "idle"
    /\ lane = w \/ RouteAcrossLanes
    /\ active' = [active EXCEPT ![w] = <<lane, user, doc>>]
    /\ phase' = [phase EXCEPT ![w] = "active"]
    /\ UNCHANGED <<cached, seen, optimized>>

Read(w) ==
    /\ phase[w] = "active"
    /\ phase' = [phase EXCEPT ![w] = "responded"]
    /\ optimized' = [optimized EXCEPT ![w] =
        active[w][1] = "cashier" /\ active[w][2] = "cashierUser"]
    /\ seen' = [seen EXCEPT ![w] =
        IF optimized'[w] /\ ReuseBindings /\ cached[w] # Empty THEN cached[w]
        ELSE active[w]]
    /\ cached' = [cached EXCEPT ![w] = IF optimized'[w] THEN seen'[w] ELSE Empty]
    /\ UNCHANGED active

Clear(w, nextPhase) ==
    /\ phase[w] # "stopped"
    /\ phase' = [phase EXCEPT ![w] = nextPhase]
    /\ active' = [active EXCEPT ![w] = Empty]
    /\ seen' = [seen EXCEPT ![w] = Empty]
    /\ optimized' = [optimized EXCEPT ![w] = FALSE]
    /\ cached' = [cached EXCEPT ![w] = IF ReuseBindings /\ nextPhase = "idle" THEN @ ELSE Empty]

Next ==
    \E w \in Workers :
        \/ Fork(w)
        \/ \E lane \in Workers, user \in Users, doc \in Documents : Accept(w, lane, user, doc)
        \/ Read(w)
        \/ Clear(w, "stopped")
        \/ phase[w] = "responded" /\ Clear(w, "idle")

Spec == Init /\ [][Next]_vars
LaneIsolation == \A w \in Workers : active[w] # Empty => active[w][1] = w
CleanFork == \A w \in Workers : phase[w] = "idle" /\ ~ReuseBindings => cached[w] = Empty
LiveBindings == \A w \in Workers : phase[w] = "responded" => seen[w] = active[w]
PermissionScope == \A w \in Workers : optimized[w] =>
    active[w][1] = "cashier" /\ active[w][2] = "cashierUser"
====
