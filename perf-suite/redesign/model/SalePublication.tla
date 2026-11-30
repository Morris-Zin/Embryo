-------------------------- MODULE SalePublication --------------------------
EXTENDS Integers, Naturals, Sequences, FiniteSets

CONSTANTS Workers, Keys, Quantities, StartingStock, MaxRevision, CheckSnapshot

VARIABLES stock, terms, prepared, receipt, ledger, payments, reply

vars == <<stock, terms, prepared, receipt, ledger, payments, reply>>
EmptyPlan == [ready |-> FALSE, staged |-> FALSE, key |-> CHOOSE k \in Keys : TRUE,
              qty |-> 0, stockRev |-> 0, valuationRev |-> 0, termsRev |-> 0,
              amount |-> 0, cost |-> 0]
EmptyReceipt == [number |-> 0, qty |-> 0, amount |-> 0]
NoResponse == [kind |-> "none", number |-> 0, amount |-> 0]

Init ==
    /\ stock = [qty |-> StartingStock, rev |-> 0, valuationRev |-> 0, rate |-> 1]
    /\ terms = [permitted |-> TRUE, price |-> 1, rev |-> 0]
    /\ prepared = [w \in Workers |-> EmptyPlan]
    /\ receipt = [k \in Keys |-> EmptyReceipt]
    /\ ledger = <<>>
    /\ payments = <<>>
    /\ reply = [w \in Workers |-> NoResponse]

OpeningCost(q) == q * stock.qty * stock.rate

Prepare(w, k, q) ==
    /\ ~prepared[w].ready
    /\ prepared' = [prepared EXCEPT ![w] =
         [ready |-> TRUE, staged |-> FALSE, key |-> k, qty |-> q, stockRev |-> stock.rev,
          valuationRev |-> stock.valuationRev, termsRev |-> terms.rev,
          amount |-> q * terms.price, cost |-> OpeningCost(q)]]
    /\ reply' = [reply EXCEPT ![w] = NoResponse]
    /\ UNCHANGED <<stock, terms, receipt, ledger, payments>>

\* The writer can stage stock and Bin rows before native accounting runs.
\* Staged rows are private to that transaction and disappear on Discard.
StageStock(w) ==
    /\ prepared[w].ready
    /\ ~prepared[w].staged
    /\ prepared' = [prepared EXCEPT ![w].staged = TRUE]
    /\ UNCHANGED <<stock, terms, receipt, ledger, payments, reply>>

Discard(w) ==
    /\ prepared[w].ready
    /\ prepared' = [prepared EXCEPT ![w] = EmptyPlan]
    /\ UNCHANGED <<stock, terms, receipt, ledger, payments, reply>>

Confirm(r) == [kind |-> "confirmed", number |-> r.number, amount |-> r.amount]
Reject(reason) == [kind |-> reason, number |-> 0, amount |-> 0]

\* Cost abstracts a valuation that depends on the exact FIFO stock snapshot.
Publish(w, k, q, amount, cost) ==
    LET r == [number |-> Len(ledger) + 1, qty |-> q, amount |-> amount] IN
    /\ stock' = [stock EXCEPT !.qty = @ - q, !.rev = @ + 1]
    /\ receipt' = [receipt EXCEPT ![k] = r]
    /\ ledger' = Append(ledger, [key |-> k, qty |-> q, openingQty |-> stock.qty,
                                  openingRate |-> stock.rate, cost |-> cost])
    /\ payments' = Append(payments, [key |-> k, amount |-> amount,
                                      currentPrice |-> terms.price])
    /\ reply' = [reply EXCEPT ![w] = Confirm(r)]

Resolve(w, k, q, amount, cost) ==
    CASE ~terms.permitted ->
           /\ reply' = [reply EXCEPT ![w] = Reject("denied")]
           /\ UNCHANGED <<stock, receipt, ledger, payments>>
      [] receipt[k].number > 0 ->
           /\ reply' = [reply EXCEPT ![w] =
                 IF receipt[k].qty = q THEN Confirm(receipt[k]) ELSE Reject("conflict")]
           /\ UNCHANGED <<stock, receipt, ledger, payments>>
      [] q > stock.qty ->
           /\ reply' = [reply EXCEPT ![w] = Reject("insufficient")]
           /\ UNCHANGED <<stock, receipt, ledger, payments>>
      [] OTHER -> Publish(w, k, q, amount, cost)

UseProjection(w) ==
    LET p == prepared[w] IN
    /\ p.staged
    /\ (~CheckSnapshot \/ (p.stockRev = stock.rev /\ p.valuationRev = stock.valuationRev
                          /\ p.termsRev = terms.rev))
    /\ Resolve(w, p.key, p.qty, p.amount, p.cost)
    /\ prepared' = [prepared EXCEPT ![w] = EmptyPlan]
    /\ UNCHANGED terms

UseNative(w, k, q) ==
    /\ ~prepared[w].ready
    /\ Resolve(w, k, q, q * terms.price, OpeningCost(q))
    /\ UNCHANGED <<terms, prepared>>

\* ERPNext can repost stock value without changing the closing quantity.
RepostValuation ==
    /\ stock.valuationRev < MaxRevision
    /\ stock' = [stock EXCEPT !.valuationRev = @ + 1, !.rate = 3 - @]
    /\ UNCHANGED <<terms, prepared, receipt, ledger, payments, reply>>

ChangeTerms ==
    /\ terms.rev < MaxRevision
    /\ \E allowed \in BOOLEAN, price \in {1, 2} :
          terms' = [permitted |-> allowed, price |-> price, rev |-> terms.rev + 1]
    /\ UNCHANGED <<stock, prepared, receipt, ledger, payments, reply>>

LoseResponse(w) ==
    /\ reply[w].kind = "confirmed"
    /\ reply' = [reply EXCEPT ![w] = NoResponse]
    /\ UNCHANGED <<stock, terms, prepared, receipt, ledger, payments>>

Next ==
    \/ \E w \in Workers, k \in Keys, q \in Quantities :
          Prepare(w, k, q) \/ UseNative(w, k, q)
    \/ \E w \in Workers : StageStock(w) \/ Discard(w) \/ UseProjection(w) \/ LoseResponse(w)
    \/ ChangeTerms
    \/ RepostValuation

Spec == Init /\ [][Next]_vars

RECURSIVE Sold(_)
Sold(moves) == IF Len(moves) = 0 THEN 0 ELSE Head(moves).qty + Sold(Tail(moves))

StockAndReceipts ==
    /\ stock.qty >= 0
    /\ stock.qty + Sold(ledger) = StartingStock
    /\ stock.rev = Len(ledger)
    /\ Len(ledger) = Len(payments)
    /\ Len(ledger) = Cardinality({k \in Keys : receipt[k].number > 0})
    /\ \A i \in DOMAIN ledger :
          LET k == ledger[i].key IN
          /\ receipt[k].number = i
          /\ receipt[k].qty = ledger[i].qty
          /\ ledger[i].openingQty = StartingStock - Sold(SubSeq(ledger, 1, i - 1))
          /\ ledger[i].cost = ledger[i].qty * ledger[i].openingQty * ledger[i].openingRate
          /\ payments[i].key = k
          /\ payments[i].amount = receipt[k].amount
          /\ payments[i].amount = ledger[i].qty * payments[i].currentPrice
    /\ \A w \in Workers : reply[w].kind = "confirmed" =>
          \E k \in Keys : reply[w] = Confirm(receipt[k]) /\ receipt[k].number > 0

ReceiptsImmutable ==
    [][\A k \in Keys : receipt[k].number > 0 => receipt'[k] = receipt[k]]_vars

=============================================================================
