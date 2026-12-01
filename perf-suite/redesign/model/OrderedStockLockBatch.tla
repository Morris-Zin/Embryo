------------------------- MODULE OrderedStockLockBatch -------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS ContinueAfterMismatch, ReverseSecondBinOrder
VARIABLES attempts, held, status, mismatch, exclusive

Txns == 1..2
Keys == 1..4  \* Item A, Item B, Bin A, Bin B in canonical order.
Vars == <<attempts, held, status, mismatch, exclusive>>

NativeOrder == <<1, 2, 3, 4>>
BatchOrder(t) == IF ReverseSecondBinOrder /\ t = 2
                 THEN <<1, 2, 4, 3>> ELSE NativeOrder

Init ==
    /\ attempts = [t \in Txns |-> <<>>]
    /\ held = [t \in Txns |-> {}]
    /\ status = [t \in Txns |-> "reading"]
    /\ mismatch \in [Txns -> 0..4]
    /\ exclusive \in SUBSET Txns

MayLock(t, key) ==
    \A u \in Txns \ {t} :
        key \notin held[u] \/ (key \in 1..2 /\ t \notin exclusive /\ u \notin exclusive)

Read(t) ==
    /\ status[t] = "reading"
    /\ Len(attempts[t]) < Len(NativeOrder)
    /\ LET pos == Len(attempts[t]) + 1
           key == BatchOrder(t)[pos]
       IN /\ MayLock(t, key)
          /\ attempts' = [attempts EXCEPT ![t] = Append(@, key)]
          /\ held' = [held EXCEPT ![t] = @ \cup {key}]
          /\ status' = [status EXCEPT ![t] =
                IF pos = mismatch[t] /\ ~ContinueAfterMismatch THEN "failed"
                ELSE IF pos = Len(NativeOrder) THEN "ready"
                ELSE "reading"]
    /\ UNCHANGED <<mismatch, exclusive>>

Finish(t) ==
    /\ status[t] \in {"failed", "ready", "reading"}
    /\ status' = [status EXCEPT ![t] =
         IF @ = "ready" THEN "committed" ELSE "rolled back"]
    /\ held' = [held EXCEPT ![t] = {}]
    /\ UNCHANGED <<attempts, mismatch, exclusive>>

Next ==
    \/ \E t \in Txns : Read(t) \/ Finish(t)
    \/ /\ \A t \in Txns : status[t] \in {"committed", "rolled back"}
       /\ UNCHANGED Vars

Spec == Init /\ [][Next]_Vars

NativePrefix ==
    \A t \in Txns :
        /\ attempts[t] = SubSeq(NativeOrder, 1, Len(attempts[t]))
        /\ mismatch[t] # 0 => Len(attempts[t]) <= mismatch[t]
        /\ status[t] \in {"ready", "committed"} =>
              /\ attempts[t] = NativeOrder
              /\ mismatch[t] = 0

LocksUntilFinish ==
    \A t \in Txns :
        IF status[t] \in {"committed", "rolled back"}
        THEN held[t] = {}
        ELSE held[t] = {attempts[t][p] : p \in 1..Len(attempts[t])}

BothBlocked ==
    \A t \in Txns :
        /\ status[t] = "reading"
        /\ LET key == BatchOrder(t)[Len(attempts[t]) + 1]
           IN ~MayLock(t, key)

NoLockCycle == ~BothBlocked
==============================================================================
