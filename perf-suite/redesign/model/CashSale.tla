----------------------------- MODULE CashSale -----------------------------
EXTENDS Naturals, Integers, FiniteSets, Sequences

CONSTANTS Keys, Items, OpeningQty, UnitPrice, UnitCosts, MaxUnitCost, MaxRequest, TicksPerCent
VARIABLES inventory, inventoryValue, receipts, pending, reply

vars == <<inventory, inventoryValue, receipts, pending, reply>>
None == [none |-> TRUE]
Requests == [Items -> 0..MaxRequest] \ { [i \in Items |-> 0] }
Capacity == [Items -> 0..OpeningQty]
Positions == 1..Cardinality(Keys)
MaxAmount == Cardinality(Items) * MaxRequest * (UnitPrice + MaxUnitCost)
Amounts == 0..MaxAmount
StockValue == [Items -> 0..(OpeningQty * MaxUnitCost + TicksPerCent)]
Journal == [cash: Amounts, receivablesDebit: Amounts, receivablesCredit: Amounts,
            sales: Amounts, cost: Amounts, stock: Amounts]
Receipt == [request: Requests, sequence: Positions, before: Capacity, after: Capacity,
            beforeValue: StockValue, afterValue: StockValue, journal: Journal]
Attempt == [request: Requests]
Reply == [request: Requests, result: {"committed", "conflict", "insufficient"}]
Posted == {k \in Keys : receipts[k] # None}

RECURSIVE SumCosts(_, _, _)
SumCosts(costs, lo, hi) ==
    IF lo > hi THEN 0
    ELSE costs[lo] + SumCosts(costs, lo + 1, hi)

OpeningValue == [i \in Items |-> SumCosts(UnitCosts[i], 1, OpeningQty) + 1]

Init ==
    /\ inventory = [i \in Items |-> OpeningQty]
    /\ inventoryValue = OpeningValue
    /\ receipts = [k \in Keys |-> None]
    /\ pending = [k \in Keys |-> None]
    /\ reply = [k \in Keys |-> None]

Submit(k, r) ==
    /\ pending[k] = None
    /\ pending' = [pending EXCEPT ![k] = [request |-> r]]
    /\ reply' = [reply EXCEPT ![k] = None]
    /\ UNCHANGED <<inventory, inventoryValue, receipts>>

LoseAttempt(k) ==
    /\ pending[k] # None \/ reply[k] # None
    /\ pending' = [pending EXCEPT ![k] = None]
    /\ reply' = [reply EXCEPT ![k] = None]
    /\ UNCHANGED <<inventory, inventoryValue, receipts>>

CanPost(r) == \A i \in Items: r[i] <= inventory[i]

RECURSIVE Units(_, _)
Units(r, items) ==
    IF items = {} THEN 0
    ELSE LET i == CHOOSE i \in items : TRUE
         IN r[i] + Units(r, items \ {i})

FifoCost(i, before, after) ==
    SumCosts(UnitCosts[i], OpeningQty - before + 1, OpeningQty - after)

RoundCents(ticks) == (ticks + (TicksPerCent \div 2)) \div TicksPerCent

ClosingValue(i, before, after, storedValue) ==
    IF before = after THEN storedValue
    ELSE IF after = 0 THEN 0
    ELSE TicksPerCent * RoundCents(storedValue - FifoCost(i, before, after))

RECURSIVE MergedStockCost(_, _, _)
MergedStockCost(beforeValue, afterValue, items) ==
    IF items = {} THEN 0
    ELSE LET i == CHOOSE i \in items : TRUE
         IN MergedStockCost(beforeValue, afterValue, items \ {i})
            - RoundCents(afterValue[i] - beforeValue[i])

JournalFor(r, beforeValue, afterValue) ==
    LET quantity == Units(r, Items)
        total == quantity * UnitPrice
        cost == MergedStockCost(beforeValue, afterValue, Items)
    IN [cash |-> total, receivablesDebit |-> total, receivablesCredit |-> total,
        sales |-> total, cost |-> cost, stock |-> cost]

Resolve(k) ==
    /\ pending[k] # None
    /\ LET r == pending[k].request
       IN IF receipts[k] # None
           THEN /\ reply' = [reply EXCEPT ![k] = [request |-> r, result |->
                              IF receipts[k].request = r THEN "committed" ELSE "conflict"]]
                /\ UNCHANGED <<inventory, inventoryValue, receipts>>
           ELSE IF CanPost(r)
                THEN /\ inventory' = [i \in Items |-> inventory[i] - r[i]]
                     /\ inventoryValue' = [i \in Items |->
                            ClosingValue(i, inventory[i], inventory'[i], inventoryValue[i])]
                     /\ receipts' = [receipts EXCEPT ![k] =
                             [request |-> r, sequence |-> 1 + Cardinality(Posted),
                              before |-> inventory, after |-> inventory',
                              beforeValue |-> inventoryValue, afterValue |-> inventoryValue',
                              journal |-> JournalFor(r, inventoryValue, inventoryValue')]]
                     /\ reply' = [reply EXCEPT ![k] = [request |-> r, result |-> "committed"]]
                ELSE /\ reply' = [reply EXCEPT ![k] = [request |-> r, result |-> "insufficient"]]
                     /\ UNCHANGED <<inventory, inventoryValue, receipts>>
    /\ pending' = [pending EXCEPT ![k] = None]

Next == \E k \in Keys: Resolve(k) \/ LoseAttempt(k) \/ (\E r \in Requests: Submit(k, r))
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ inventory \in Capacity
    /\ inventoryValue \in StockValue
    /\ receipts \in [Keys -> Receipt \cup {None}]
    /\ pending \in [Keys -> Attempt \cup {None}]
    /\ reply \in [Keys -> Reply \cup {None}]

RECURSIVE Sold(_, _)
Sold(keys, item) ==
    IF keys = {} THEN 0
    ELSE LET k == CHOOSE k \in keys : TRUE
         IN receipts[k].request[item] + Sold(keys \ {k}, item)

StockConserved == \A i \in Items: inventory[i] = OpeningQty - Sold(Posted, i)

ContiguousReceipts ==
    {receipts[k].sequence : k \in Posted} = 1..Cardinality(Posted)

SerialReceipts ==
    \A k \in Posted:
        LET rec == receipts[k]
            earlier == {p \in Posted: receipts[p].sequence < rec.sequence}
        IN \A i \in Items:
            /\ rec.before[i] = OpeningQty - Sold(earlier, i)
            /\ rec.after[i] = rec.before[i] - rec.request[i]

ReceiptsMatchReplies ==
    \A k \in Keys:
        LET response == reply[k] IN response # None =>
            CASE response.result = "committed" -> /\ k \in Posted
                                                  /\ receipts[k].request = response.request
              [] response.result = "conflict" -> /\ k \in Posted
                                                 /\ receipts[k].request # response.request
              [] response.result = "insufficient" -> /\ k \notin Posted
                                                     /\ ~CanPost(response.request)

Immutability ==
    [][\A k \in Posted: receipts'[k] = receipts[k]]_vars

BalancedProjection ==
    \A k \in Posted:
        LET j == receipts[k].journal
        IN /\ j.cash + j.receivablesDebit + j.cost = j.receivablesCredit + j.sales + j.stock
           /\ j.cash = Units(receipts[k].request, Items) * UnitPrice

RECURSIVE RecordedStockDecrease(_, _)
RecordedStockDecrease(keys, item) ==
    IF keys = {} THEN 0
    ELSE LET k == CHOOSE k \in keys : TRUE
         IN receipts[k].beforeValue[item] - receipts[k].afterValue[item]
            + RecordedStockDecrease(keys \ {k}, item)

FifoValueConserved ==
    /\ \A i \in Items:
           /\ RecordedStockDecrease(Posted, i) + inventoryValue[i] = OpeningValue[i]
           /\ inventory[i] = 0 => inventoryValue[i] = 0
    /\ \A k \in Posted:
           LET rec == receipts[k]
               earlier == {p \in Posted: receipts[p].sequence < rec.sequence}
           IN /\ rec.journal.stock =
                     MergedStockCost(rec.beforeValue, rec.afterValue, Items)
              /\ \A i \in Items:
                   /\ rec.beforeValue[i] = OpeningValue[i] - RecordedStockDecrease(earlier, i)
                   /\ rec.request[i] = 0 => rec.afterValue[i] = rec.beforeValue[i]
                   /\ (rec.request[i] > 0 /\ rec.after[i] > 0) =>
                          LET raw == rec.beforeValue[i] - FifoCost(i, rec.before[i], rec.after[i])
                              error == rec.afterValue[i] - raw
                          IN /\ rec.afterValue[i] % TicksPerCent = 0
                             /\ -(TicksPerCent \div 2) < error
                             /\ error <= TicksPerCent \div 2

ExampleCosts ==
    [i \in Items |-> IF i = CHOOSE exemplar \in Items: TRUE THEN <<83, 83, 147>> ELSE <<127, 61, 94>>]
=============================================================================
