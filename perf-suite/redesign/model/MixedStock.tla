----------------------------- MODULE MixedStock -----------------------------
EXTENDS Integers, FiniteSets

CONSTANTS Hub, Shop, ReceiveKey, TransferKey, SaleKey, CheckSource, CheckTarget
VARIABLES stock, receipt, pending, response

vars == <<stock, receipt, pending, response>>
Warehouses == {Hub, Shop}
Keys == {ReceiveKey, TransferKey, SaleKey}
Types == [key \in Keys |-> IF key = ReceiveKey THEN "receive" ELSE IF key = TransferKey THEN "transfer" ELSE "sale"]
Opening == [wh \in Warehouses |-> IF wh = Hub THEN 2 ELSE 1]
Absent == [none |-> TRUE]
Quantity == 1..2
Result == {"committed", "conflict", "insufficient"}
Stock == [Warehouses -> 0..5]
Receipts == [qty: Quantity, before: Stock, after: Stock, sequence: 1..3]
Replies == [qty: Quantity, result: Result]
Done == {key \in Keys : receipt[key] # Absent}

Init ==
    /\ stock = Opening
    /\ receipt = [key \in Keys |-> Absent]
    /\ pending = [key \in Keys |-> Absent]
    /\ response = [key \in Keys |-> Absent]

Start(key, qty) ==
    /\ pending[key] = Absent
    /\ pending' = [pending EXCEPT ![key] = [qty |-> qty, before |-> stock]]
    /\ response' = [response EXCEPT ![key] = Absent]
    /\ UNCHANGED <<stock, receipt>>

Drop(key) ==
    /\ pending[key] # Absent \/ response[key] # Absent
    /\ pending' = [pending EXCEPT ![key] = Absent]
    /\ response' = [response EXCEPT ![key] = Absent]
    /\ UNCHANGED <<stock, receipt>>

Delta(kind, wh, qty) ==
    CASE kind = "receive" -> IF wh = Hub THEN qty ELSE 0
      [] kind = "transfer" -> IF wh = Hub THEN -qty ELSE qty
      [] kind = "sale" -> IF wh = Shop THEN -qty ELSE 0

Enough(kind, qty) ==
    CASE kind = "receive" -> TRUE
      [] kind = "transfer" -> stock[Hub] >= qty
      [] kind = "sale" -> stock[Shop] >= qty

TransferSnapshotCurrent(plan) ==
    /\ (~CheckSource \/ plan.before[Hub] = stock[Hub])
    /\ (~CheckTarget \/ plan.before[Shop] = stock[Shop])

RefreshTransfer ==
    /\ pending[TransferKey] # Absent
    /\ pending[TransferKey].before # stock
    /\ pending' = [pending EXCEPT ![TransferKey].before = stock]
    /\ UNCHANGED <<stock, receipt, response>>

Finish(key) ==
    /\ pending[key] # Absent
    /\ (key = TransferKey /\ key \notin Done) => TransferSnapshotCurrent(pending[key])
    /\ pending' = [pending EXCEPT ![key] = Absent]
    /\ LET qty == pending[key].qty
           kind == Types[key]
           before == IF kind = "transfer" THEN pending[key].before ELSE stock
       IN IF key \in Done
           THEN /\ UNCHANGED <<stock, receipt>>
                /\ response' = [response EXCEPT ![key] =
                      [qty |-> qty, result |-> IF receipt[key].qty = qty THEN "committed" ELSE "conflict"]]
           ELSE IF Enough(kind, qty)
                THEN /\ stock' = [wh \in Warehouses |-> before[wh] + Delta(kind, wh, qty)]
                     /\ receipt' = [receipt EXCEPT ![key] =
                           [qty |-> qty, before |-> stock, after |-> stock',
                            sequence |-> 1 + Cardinality(Done)]]
                     /\ response' = [response EXCEPT ![key] = [qty |-> qty, result |-> "committed"]]
                ELSE /\ UNCHANGED <<stock, receipt>>
                     /\ response' = [response EXCEPT ![key] = [qty |-> qty, result |-> "insufficient"]]

Next ==
    \/ RefreshTransfer
    \/ \E key \in Keys: Drop(key) \/ Finish(key) \/ (\E qty \in Quantity: Start(key, qty))
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ stock \in Stock
    /\ receipt \in [Keys -> Receipts \cup {Absent}]
    /\ pending \in [Keys -> [qty: Quantity, before: Stock] \cup {Absent}]
    /\ response \in [Keys -> Replies \cup {Absent}]

RECURSIVE PostedDelta(_, _)
PostedDelta(keys, wh) ==
    IF keys = {} THEN 0
    ELSE LET key == CHOOSE k \in keys : TRUE
         IN Delta(Types[key], wh, receipt[key].qty) + PostedDelta(keys \ {key}, wh)

StockConservation == \A wh \in Warehouses: stock[wh] = Opening[wh] + PostedDelta(Done, wh)

SerialAtomicReceipts ==
    /\ {receipt[key].sequence : key \in Done} = 1..Cardinality(Done)
    /\ \A key \in Done:
           LET rec == receipt[key]
               previous == {k \in Done : receipt[k].sequence < rec.sequence}
           IN \A wh \in Warehouses:
               /\ rec.before[wh] = Opening[wh] + PostedDelta(previous, wh)
               /\ rec.after[wh] = rec.before[wh] + Delta(Types[key], wh, rec.qty)

ResponsesMatch ==
    \A key \in Keys:
        LET reply == response[key]
        IN reply # Absent =>
            CASE reply.result = "committed" -> /\ key \in Done
                                                /\ receipt[key].qty = reply.qty
              [] reply.result = "conflict" -> /\ key \in Done
                                               /\ receipt[key].qty # reply.qty
              [] reply.result = "insufficient" -> key \notin Done

Immutable == [][\A key \in Done: receipt'[key] = receipt[key]]_vars

=============================================================================
