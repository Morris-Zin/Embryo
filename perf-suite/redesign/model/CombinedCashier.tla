---- MODULE CombinedCashier ----
EXTENDS Naturals, TLC

CONSTANTS ReuseStaleBatch, FallBackAfterStage
VARIABLES master, tx, result, committed
vars == <<master, tx, result, committed>>

Unstarted == [phase |-> "idle", view |-> 0, price |-> 0, bin |-> 0,
              dirty |-> FALSE, batched |-> FALSE, authorized |-> FALSE,
              stock |-> 0, gl |-> 0]

Init ==
    /\ master = 0
    /\ tx = Unstarted
    /\ result = [actual |-> <<0, 0>>, native |-> <<0, 0>>]
    /\ committed = [stock |-> 0, gl |-> 0, authorized |-> TRUE]

Begin(allowed) ==
    /\ tx.phase = "idle"
    /\ tx' = [Unstarted EXCEPT !.phase = "read", !.view = master, !.authorized = allowed]
    /\ UNCHANGED <<master, result, committed>>

ConcurrentWrite ==
    /\ master = 0
    /\ master' = 1
    /\ UNCHANGED <<tx, result, committed>>

Prepare ==
    /\ tx.phase = "read" /\ ~tx.batched /\ ~tx.dirty /\ tx.authorized
    /\ tx' = [tx EXCEPT !.price = tx.view, !.bin = tx.view, !.batched = TRUE]
    /\ UNCHANGED <<master, result, committed>>

LocalWrite ==
    /\ tx.phase = "read" /\ tx.view < 2 /\ tx.authorized
    /\ tx' = [tx EXCEPT !.view = 2, !.dirty = TRUE]
    /\ UNCHANGED <<master, result, committed>>

Read(eligible) ==
    /\ tx.phase = "read" /\ tx.authorized
    /\ LET usable == eligible /\ tx.batched /\ (~tx.dirty \/ ReuseStaleBatch)
       IN result' = [actual |-> IF usable THEN <<tx.price, tx.bin>> ELSE <<tx.view, tx.view>>,
                     native |-> <<tx.view, tx.view>>]
    /\ UNCHANGED <<master, tx, committed>>

ChoosePath(eligible) ==
    /\ tx.phase = "read" /\ tx.authorized
    /\ tx' = [tx EXCEPT !.phase = IF eligible THEN "prepared" ELSE "native"]
    /\ UNCHANGED <<master, result, committed>>

StageStock ==
    /\ tx.phase \in {"prepared", "native"}
    /\ tx' = [tx EXCEPT !.phase = "stock", !.stock = @ + 1]
    /\ UNCHANGED <<master, result, committed>>

FallBack ==
    /\ tx.phase = "prepared" \/ (FallBackAfterStage /\ tx.phase = "stock" /\ tx.stock < 2)
    /\ tx' = [tx EXCEPT !.phase = "native"]
    /\ UNCHANGED <<master, result, committed>>

StageAccounting ==
    /\ tx.phase = "stock"
    /\ tx' = [tx EXCEPT !.phase = "accounted", !.gl = tx.stock]
    /\ UNCHANGED <<master, result, committed>>

Commit ==
    /\ tx.phase = "accounted"
    /\ committed' = [stock |-> tx.stock, gl |-> tx.gl, authorized |-> tx.authorized]
    /\ tx' = Unstarted
    /\ UNCHANGED <<master, result>>

Abort ==
    /\ tx.phase # "idle"
    /\ tx' = Unstarted
    /\ UNCHANGED <<master, result, committed>>

Next ==
    \/ Begin(TRUE) \/ Begin(FALSE) \/ ConcurrentWrite \/ Prepare \/ LocalWrite
    \/ Read(TRUE) \/ Read(FALSE) \/ ChoosePath(TRUE) \/ ChoosePath(FALSE)
    \/ StageStock \/ FallBack \/ StageAccounting \/ Commit \/ Abort

Spec == Init /\ [][Next]_vars
ReadsMatchNative == result.actual = result.native
SingleAuthorizedCommit ==
    committed.stock = committed.gl /\ committed.stock <= 1 /\ committed.authorized
====
