---- MODULE LedgerBatch ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Workers, Keys, Lines, LegSize, AccountBeforeFlush
ASSUME /\ LegSize > 0
       /\ Lines % LegSize = 0

VARIABLES pending, published
vars == <<pending, published>>

Empty ==
    [key |-> CHOOSE k \in Keys : TRUE, active |-> FALSE, rows |-> <<>>,
     written |-> <<>>, posted |-> FALSE, pricedOn |-> <<>>]

Init ==
    /\ pending = [w \in Workers |-> Empty]
    /\ published = [k \in Keys |-> Empty]

Begin(w, k) ==
    /\ ~pending[w].active
    /\ pending' = [pending EXCEPT ![w] = [Empty EXCEPT !.key = k, !.active = TRUE]]
    /\ UNCHANGED published

Stage(w) ==
    LET tx == pending[w] IN
    /\ tx.active
    /\ Len(tx.rows) < Lines
    /\ Len(tx.rows) < Len(tx.written) + LegSize
    /\ pending' = [pending EXCEPT ![w].rows = Append(@, Len(@) + 1)]
    /\ UNCHANGED published

Flush(w) ==
    LET tx == pending[w] IN
    /\ tx.active
    /\ Len(tx.rows) = Len(tx.written) + LegSize
    /\ pending' = [pending EXCEPT ![w].written = tx.rows]
    /\ UNCHANGED published

Account(w) ==
    LET tx == pending[w] IN
    /\ tx.active
    /\ ~tx.posted
    /\ AccountBeforeFlush \/ Len(tx.written) = Lines
    /\ pending' = [pending EXCEPT ![w].posted = TRUE, ![w].pricedOn = tx.written]
    /\ UNCHANGED published

Commit(w) ==
    LET tx == pending[w] IN
    /\ tx.active
    /\ tx.posted
    /\ Len(tx.written) = Lines
    /\ published' =
          IF published[tx.key].active THEN published
          ELSE [published EXCEPT ![tx.key] = tx]
    /\ pending' = [pending EXCEPT ![w] = Empty]

Abort(w) ==
    /\ pending[w].active
    /\ pending' = [pending EXCEPT ![w] = Empty]
    /\ UNCHANGED published

Next ==
    \E w \in Workers :
        \/ \E k \in Keys : Begin(w, k)
        \/ Stage(w)
        \/ Flush(w)
        \/ Account(w)
        \/ Commit(w)
        \/ Abort(w)

Spec == Init /\ [][Next]_vars

AllRowsInNativeOrder == [i \in 1..Lines |-> i]

PublishedRowsMatchAccounting ==
    \A k \in Keys :
        LET tx == published[k] IN
        tx.active => /\ tx.key = k
                     /\ tx.rows = AllRowsInNativeOrder
                     /\ tx.written = tx.rows
                     /\ tx.posted
                     /\ tx.pricedOn = tx.rows

CommittedRowsImmutable ==
    [][\A k \in Keys : published[k].active => published'[k] = published[k]]_vars

====
