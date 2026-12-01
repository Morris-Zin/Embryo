-------------------------------- MODULE StockLocks --------------------------------
(*
TLA+ abstraction of ADR 0003 ordered stock locking in
apps/khitmee_ops/khitmee_ops/api/stock_locks.py.

Action to implementation mapping:
  initial acquiring state   before_submit entry through lock_stock_voucher_before_submit()
                            or lock_stock_coordinates()
  Acquire                   acquire_stock_plan()'s canonical loop over existing Bin rows,
                            and the legacy lock_existing_bins() path; Bin identities are
                            the small integers 1 < 2 so the global acquisition order is total
  BeginWrite                returning from acquire_stock_plan()/lock_stock_coordinates() and
                            starting native SLE/Bin mutation while locks are held
  EndWrite                  outer transaction commit/rollback, represented by releasing all
                            locks together (clear_transaction_stock_locks)

The worst-case model gives both writers both bins. In the correct configuration both use the
same global order. The unordered mutation gives w2 the reverse order. The skip-lock mutation
lets a writer enter the write critical section without first owning every bin.
*)
EXTENDS Naturals, FiniteSets

CONSTANTS Writers, Bins, Ordered, SkipLock

VARIABLES pc, held

vars == <<pc, held>>

Needs(w) == Bins

PreferredOrder(w) ==
    IF Ordered THEN <<1, 2>> ELSE IF w = "w1" THEN <<1, 2>> ELSE <<2, 1>>

NextBin(w) ==
    LET order == PreferredOrder(w) IN
    IF order[1] \notin held[w] THEN order[1]
    ELSE IF order[2] \notin held[w] THEN order[2]
    ELSE 0

TypeOK ==
    /\ pc \in [Writers -> {"acquiring", "writing", "done"}]
    /\ held \in [Writers -> SUBSET Bins]
    /\ Bins = {1, 2}

Init ==
    /\ pc = [w \in Writers |-> "acquiring"]
    /\ held = [w \in Writers |-> {}]

Acquire(w) ==
    LET b == NextBin(w) IN
    /\ pc[w] = "acquiring"
    /\ b # 0
    /\ \A x \in Writers: b \notin held[x]
    /\ held' = [held EXCEPT ![w] = held[w] \cup {b}]
    /\ UNCHANGED pc

BeginWrite(w) ==
    /\ pc[w] = "acquiring"
    /\ (SkipLock \/ held[w] = Needs(w))
    /\ pc' = [pc EXCEPT ![w] = "writing"]
    /\ UNCHANGED held

EndWrite(w) ==
    /\ pc[w] = "writing"
    /\ pc' = [pc EXCEPT ![w] = "done"]
    /\ held' = [held EXCEPT ![w] = {}]

Next ==
    \/ \E w \in Writers: Acquire(w)
    \/ \E w \in Writers: BeginWrite(w)
    \/ \E w \in Writers: EndWrite(w)

Fairness ==
    /\ \A w \in Writers: SF_vars(Acquire(w))
    /\ \A w \in Writers: SF_vars(BeginWrite(w))
    /\ \A w \in Writers: SF_vars(EndWrite(w))

Spec == Init /\ [][Next]_vars /\ Fairness

NoDoubleHold ==
    \A b \in Bins: Cardinality({w \in Writers: b \in held[w]}) <= 1

NoWriterOverlap ==
    \A b \in Bins: Cardinality({w \in Writers: pc[w] = "writing" /\ b \in Needs(w)}) <= 1

AllWritersDone == <>(\A w \in Writers: pc[w] = "done")

=============================================================================
