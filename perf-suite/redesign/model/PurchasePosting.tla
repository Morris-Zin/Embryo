-------------------------- MODULE PurchasePosting --------------------------
EXTENDS Integers, FiniteSets

CONSTANT InvoiceKeys
VARIABLES received, invoices, billedBy, moved, accounts, responses

vars == <<received, invoices, billedBy, moved, accounts, responses>>
None == [none |-> TRUE]
Amounts == 1..2
Outcomes == {"missing_or_different", "already_billed", "conflict", "committed"}
Balances == [source: 0..6, target: 0..6, adjustment: -2..2, unbilled: -2..0, payable: -2..0]
Opening == [source |-> 4, target |-> 1, adjustment |-> 0, unbilled |-> 0, payable |-> 0]
Committed == {key \in InvoiceKeys: invoices[key] # None}

Init ==
    /\ received = 0
    /\ invoices = [key \in InvoiceKeys |-> None]
    /\ billedBy = None
    /\ moved = None
    /\ accounts = Opening
    /\ responses = [key \in InvoiceKeys |-> None]

Receive(amount) ==
    /\ received = 0
    /\ received' = amount
    /\ accounts' = [accounts EXCEPT !.source = @ + amount, !.unbilled = @ - amount]
    /\ UNCHANGED <<invoices, billedBy, moved, responses>>

Move(outward, inward) ==
    /\ moved = None
    /\ moved' = [outward |-> outward, inward |-> inward]
    /\ accounts' = [accounts EXCEPT
           !.source = @ - outward, !.target = @ + inward, !.adjustment = @ + outward - inward]
    /\ UNCHANGED <<received, invoices, billedBy, responses>>

Bill(key, amount) ==
    LET result ==
        CASE key \in Committed -> IF invoices[key].amount = amount THEN "committed" ELSE "conflict"
          [] received # amount -> "missing_or_different"
          [] billedBy # None -> "already_billed"
          [] OTHER -> "committed"
    IN /\ responses' = [responses EXCEPT ![key] = [amount |-> amount, result |-> result]]
       /\ IF result = "committed" /\ key \notin Committed
             THEN /\ invoices' = [invoices EXCEPT ![key] = [amount |-> amount]]
                  /\ billedBy' = [invoice |-> key]
                  /\ accounts' = [accounts EXCEPT !.unbilled = @ + amount, !.payable = @ - amount]
             ELSE UNCHANGED <<invoices, billedBy, accounts>>
       /\ UNCHANGED <<received, moved>>

Lose(key) ==
    /\ responses[key] # None
    /\ responses' = [responses EXCEPT ![key] = None]
    /\ UNCHANGED <<received, invoices, billedBy, moved, accounts>>

Next ==
    \/ \E amount \in Amounts: Receive(amount)
    \/ \E outward, inward \in Amounts: Move(outward, inward)
    \/ \E key \in InvoiceKeys: Lose(key) \/ (\E amount \in Amounts: Bill(key, amount))

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ received \in 0..2
    /\ invoices \in [InvoiceKeys -> [amount: Amounts] \cup {None}]
    /\ billedBy \in [invoice: InvoiceKeys] \cup {None}
    /\ moved \in [outward: Amounts, inward: Amounts] \cup {None}
    /\ accounts \in Balances
    /\ responses \in [InvoiceKeys -> [amount: Amounts, result: Outcomes] \cup {None}]

ExactlyOneInvoice ==
    IF billedBy = None THEN Committed = {}
    ELSE /\ Committed = {billedBy.invoice}
         /\ received > 0
         /\ invoices[billedBy.invoice].amount = received

ClearingAccounts ==
    /\ accounts.unbilled = IF billedBy = None THEN -received ELSE 0
    /\ accounts.payable = IF billedBy = None THEN 0 ELSE -received

Balanced ==
    accounts.source + accounts.target + accounts.adjustment + accounts.unbilled + accounts.payable
        = Opening.source + Opening.target

TransferAdjustment ==
    LET outward == IF moved = None THEN 0 ELSE moved.outward
        inward == IF moved = None THEN 0 ELSE moved.inward
    IN /\ accounts.source = Opening.source + received - outward
       /\ accounts.target = Opening.target + inward
       /\ accounts.adjustment = outward - inward

Replay ==
    \A key \in InvoiceKeys:
        LET response == responses[key]
        IN response # None =>
              CASE response.result = "committed" -> /\ key \in Committed
                                                    /\ invoices[key].amount = response.amount
                [] response.result = "conflict" -> /\ key \in Committed
                                                   /\ invoices[key].amount # response.amount
                [] OTHER -> key \notin Committed

Immutable == [][\A key \in Committed: invoices'[key] = invoices[key]]_vars
=============================================================================
