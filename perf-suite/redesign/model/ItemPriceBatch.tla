---- MODULE ItemPriceBatch ----
EXTENDS FiniteSets, Sequences

CONSTANTS Workers, Item, OtherItem, Selling, Special, LivePrefetch, ReuseAfterWrite

Items == {Item, OtherItem}
Lists == {Selling, Special}
Keys == Items \X Lists
Offers == {<<>>, <<1>>, <<2>>, <<1, 2>>}
InitialPrices == [k \in Keys |-> IF k = <<Item, Selling>> THEN <<1>>
                                 ELSE IF k[1] = OtherItem THEN <<1, 2>> ELSE <<>>]
Closed == [open |-> FALSE, view |-> InitialPrices, dirty |-> FALSE,
           list |-> Selling, ready |-> FALSE, batch |-> InitialPrices]

VARIABLES database, tx, lastRead
vars == <<database, tx, lastRead>>

Init ==
    /\ database = InitialPrices
    /\ tx = [w \in Workers |-> Closed]
    /\ lastRead = [expected |-> <<>>, actual |-> <<>>]

Begin(w) ==
    /\ ~tx[w].open
    /\ tx' = [tx EXCEPT ![w] = [Closed EXCEPT !.open = TRUE, !.view = database]]
    /\ UNCHANGED <<database, lastRead>>

Prepare(w, list) ==
    /\ tx[w].open /\ ~tx[w].dirty /\ ~tx[w].ready
    /\ tx' = [tx EXCEPT ![w].list = list, ![w].ready = TRUE,
                ![w].batch = IF LivePrefetch THEN database ELSE tx[w].view]
    /\ UNCHANGED <<database, lastRead>>

InTransactionWrite(w, key, offers) ==
    /\ tx[w].open /\ ~tx[w].dirty
    /\ tx' = [tx EXCEPT ![w].dirty = TRUE, ![w].view[key] = offers]
    /\ UNCHANGED <<database, lastRead>>

ConcurrentWrite ==
    /\ database = InitialPrices
    /\ database' = [database EXCEPT ![<<Item, Selling>>] = <<2>>]
    /\ UNCHANGED <<tx, lastRead>>

ReadPrice(w, key) ==
    /\ tx[w].open
    /\ LET t == tx[w]
           exact == t.view[key]
           batchUsable == t.ready /\ t.list = key[2] /\ Len(t.batch[key]) = 1
                            /\ (~t.dirty \/ ReuseAfterWrite)
       IN lastRead' = [expected |-> exact, actual |-> IF batchUsable THEN t.batch[key] ELSE exact]
    /\ UNCHANGED <<database, tx>>

End(w) ==
    /\ tx[w].open
    /\ tx' = [tx EXCEPT ![w] = Closed]
    /\ UNCHANGED <<database, lastRead>>

Next ==
    \/ ConcurrentWrite
    \/ \E w \in Workers :
           \/ Begin(w) \/ End(w)
           \/ \E list \in Lists : Prepare(w, list)
           \/ \E k \in Keys : ReadPrice(w, k) \/ (\E offers \in Offers : InTransactionWrite(w, k, offers))

Spec == Init /\ [][Next]_vars
ReadsAsNative == lastRead.actual = lastRead.expected
====
