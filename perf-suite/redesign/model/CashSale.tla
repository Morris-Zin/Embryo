----------------------------- MODULE CashSale -----------------------------
EXTENDS Naturals, Integers, FiniteSets

CONSTANTS Keys, Items, OpeningQty, UnitPrice, UnitCost, MaxRequest
VARIABLES inventory, receipts, pending, reply

vars == <<inventory, receipts, pending, reply>>
None == [none |-> TRUE]
Requests == [Items -> 0..MaxRequest] \ { [i \in Items |-> 0] }
Capacity == [Items -> 0..OpeningQty]
Positions == 1..Cardinality(Keys)
MaxAmount == Cardinality(Items) * MaxRequest * (UnitPrice + UnitCost)
Amounts == 0..MaxAmount
Journal == [cash: Amounts, receivablesDebit: Amounts, receivablesCredit: Amounts,
            sales: Amounts, cost: Amounts, stock: Amounts]
Receipt == [request: Requests, sequence: Positions, before: Capacity, after: Capacity,
            journal: Journal]
Attempt == [key: Keys, request: Requests]
Reply == [key: Keys, request: Requests, result: {"committed", "conflict", "insufficient"}]
Posted == {k \in Keys : receipts[k] # None}

Init ==
    /\ inventory = [i \in Items |-> OpeningQty]
    /\ receipts = [k \in Keys |-> None]
    /\ pending = None
    /\ reply = None

Submit(k, r) ==
    /\ pending = None
    /\ pending' = [key |-> k, request |-> r]
    /\ reply' = None
    /\ UNCHANGED <<inventory, receipts>>

Crash ==
    /\ pending # None \/ reply # None
    /\ pending' = None
    /\ reply' = None
    /\ UNCHANGED <<inventory, receipts>>

CanPost(r) == \A i \in Items: r[i] <= inventory[i]

RECURSIVE Units(_, _)
Units(r, items) ==
    IF items = {} THEN 0
    ELSE LET i == CHOOSE i \in items : TRUE
         IN r[i] + Units(r, items \ {i})

JournalFor(r) ==
    LET quantity == Units(r, Items)
        total == quantity * UnitPrice
        cost == quantity * UnitCost
    IN [cash |-> total, receivablesDebit |-> total, receivablesCredit |-> total,
        sales |-> total, cost |-> cost, stock |-> cost]

Resolve ==
    /\ pending # None
    /\ LET k == pending.key
           r == pending.request
       IN IF receipts[k] # None
           THEN /\ reply' = [key |-> k, request |-> r, result |->
                              IF receipts[k].request = r THEN "committed" ELSE "conflict"]
                /\ UNCHANGED <<inventory, receipts>>
           ELSE IF CanPost(r)
                THEN /\ inventory' = [i \in Items |-> inventory[i] - r[i]]
                     /\ receipts' = [receipts EXCEPT ![k] =
                             [request |-> r, sequence |-> 1 + Cardinality(Posted),
                              before |-> inventory, after |-> inventory', journal |-> JournalFor(r)]]
                     /\ reply' = [key |-> k, request |-> r, result |-> "committed"]
                ELSE /\ reply' = [key |-> k, request |-> r, result |-> "insufficient"]
                     /\ UNCHANGED <<inventory, receipts>>
    /\ pending' = None

Next == Resolve \/ Crash \/ (\E k \in Keys, r \in Requests: Submit(k, r))
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ inventory \in Capacity
    /\ receipts \in [Keys -> Receipt \cup {None}]
    /\ pending \in Attempt \cup {None}
    /\ reply \in Reply \cup {None}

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
            /\ rec.after[i] * UnitCost = rec.before[i] * UnitCost - rec.request[i] * UnitCost

ReceiptsMatchReplies ==
    reply # None =>
        CASE reply.result = "committed" -> /\ reply.key \in Posted
                                           /\ receipts[reply.key].request = reply.request
          [] reply.result = "conflict" -> /\ reply.key \in Posted
                                          /\ receipts[reply.key].request # reply.request
          [] reply.result = "insufficient" -> /\ reply.key \notin Posted
                                              /\ ~CanPost(reply.request)

Immutability ==
    [][\A k \in Posted: receipts'[k] = receipts[k]]_vars

BalancedProjection ==
    \A k \in Posted:
        LET j == receipts[k].journal
        IN /\ j.cash + j.receivablesDebit + j.cost = j.receivablesCredit + j.sales + j.stock
           /\ j.cash = Units(receipts[k].request, Items) * UnitPrice
           /\ j.stock = Units(receipts[k].request, Items) * UnitCost
=============================================================================
