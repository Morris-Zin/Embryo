----------------------------- MODULE CashSale -----------------------------
EXTENDS Naturals, Integers, FiniteSets, Sequences

CONSTANTS Keys, Items, OpeningQty, UnitPrice, UnitCosts, MaxUnitCost, MaxRequest
VARIABLES inventory, receipts, pending, reply

vars == <<inventory, receipts, pending, reply>>
None == [none |-> TRUE]
Requests == [Items -> 0..MaxRequest] \ { [i \in Items |-> 0] }
Capacity == [Items -> 0..OpeningQty]
Positions == 1..Cardinality(Keys)
MaxAmount == Cardinality(Items) * MaxRequest * (UnitPrice + MaxUnitCost)
Amounts == 0..MaxAmount
Journal == [cash: Amounts, receivablesDebit: Amounts, receivablesCredit: Amounts,
            sales: Amounts, cost: Amounts, stock: Amounts]
Receipt == [request: Requests, sequence: Positions, before: Capacity, after: Capacity,
            journal: Journal]
Attempt == [request: Requests]
Reply == [request: Requests, result: {"committed", "conflict", "insufficient"}]
Posted == {k \in Keys : receipts[k] # None}

Init ==
    /\ inventory = [i \in Items |-> OpeningQty]
    /\ receipts = [k \in Keys |-> None]
    /\ pending = [k \in Keys |-> None]
    /\ reply = [k \in Keys |-> None]

Submit(k, r) ==
    /\ pending[k] = None
    /\ pending' = [pending EXCEPT ![k] = [request |-> r]]
    /\ reply' = [reply EXCEPT ![k] = None]
    /\ UNCHANGED <<inventory, receipts>>

LoseAttempt(k) ==
    /\ pending[k] # None \/ reply[k] # None
    /\ pending' = [pending EXCEPT ![k] = None]
    /\ reply' = [reply EXCEPT ![k] = None]
    /\ UNCHANGED <<inventory, receipts>>

CanPost(r) == \A i \in Items: r[i] <= inventory[i]

RECURSIVE Units(_, _)
Units(r, items) ==
    IF items = {} THEN 0
    ELSE LET i == CHOOSE i \in items : TRUE
         IN r[i] + Units(r, items \ {i})

RECURSIVE SumCosts(_, _, _)
SumCosts(costs, lo, hi) ==
    IF lo > hi THEN 0
    ELSE costs[lo] + SumCosts(costs, lo + 1, hi)

RECURSIVE CostOf(_, _, _)
CostOf(before, after, items) ==
    IF items = {} THEN 0
    ELSE LET i == CHOOSE i \in items : TRUE
         IN SumCosts(UnitCosts[i], OpeningQty - before[i] + 1, OpeningQty - after[i])
            + CostOf(before, after, items \ {i})

JournalFor(r, before, after) ==
    LET quantity == Units(r, Items)
        total == quantity * UnitPrice
        cost == CostOf(before, after, Items)
    IN [cash |-> total, receivablesDebit |-> total, receivablesCredit |-> total,
        sales |-> total, cost |-> cost, stock |-> cost]

Resolve(k) ==
    /\ pending[k] # None
    /\ LET r == pending[k].request
       IN IF receipts[k] # None
           THEN /\ reply' = [reply EXCEPT ![k] = [request |-> r, result |->
                              IF receipts[k].request = r THEN "committed" ELSE "conflict"]]
                /\ UNCHANGED <<inventory, receipts>>
           ELSE IF CanPost(r)
                THEN /\ inventory' = [i \in Items |-> inventory[i] - r[i]]
                     /\ receipts' = [receipts EXCEPT ![k] =
                             [request |-> r, sequence |-> 1 + Cardinality(Posted),
                              before |-> inventory, after |-> inventory',
                              journal |-> JournalFor(r, inventory, inventory')]]
                     /\ reply' = [reply EXCEPT ![k] = [request |-> r, result |-> "committed"]]
                ELSE /\ reply' = [reply EXCEPT ![k] = [request |-> r, result |-> "insufficient"]]
                     /\ UNCHANGED <<inventory, receipts>>
    /\ pending' = [pending EXCEPT ![k] = None]

Next == \E k \in Keys: Resolve(k) \/ LoseAttempt(k) \/ (\E r \in Requests: Submit(k, r))
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ inventory \in Capacity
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

RECURSIVE PostedCost(_)
PostedCost(keys) ==
    IF keys = {} THEN 0
    ELSE LET k == CHOOSE k \in keys : TRUE
         IN receipts[k].journal.stock + PostedCost(keys \ {k})

RECURSIVE RemainingValue(_, _)
RemainingValue(stock, items) ==
    IF items = {} THEN 0
    ELSE LET i == CHOOSE i \in items : TRUE
         IN SumCosts(UnitCosts[i], OpeningQty - stock[i] + 1, OpeningQty)
            + RemainingValue(stock, items \ {i})

FifoValueConserved ==
    /\ PostedCost(Posted) + RemainingValue(inventory, Items)
       = RemainingValue([i \in Items |-> OpeningQty], Items)
    /\ \A k \in Posted:
           LET rec == receipts[k]
           IN rec.journal.stock = RemainingValue(rec.before, Items) - RemainingValue(rec.after, Items)

ExampleCosts ==
    [i \in Items |-> IF i = CHOOSE exemplar \in Items: TRUE THEN <<83, 83, 147>> ELSE <<127, 61, 93>>]
=============================================================================
