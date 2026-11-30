---- MODULE CoveredLedgerProjection ----
EXTENDS Naturals, Sequences

CONSTANT FoldVoucherType

Kinds == {"sale", "delivery", "other", "SALE"}
Rows == [kind: Kinds, value: {2, 7}]
Streams == [1..3 -> Rows]

VARIABLES ledger, scan
vars == <<ledger, scan>>

Encode(kind) ==
    CASE kind = "sale" \/ (FoldVoucherType /\ kind = "SALE") -> 1
      [] kind = "delivery" -> 2
      [] OTHER -> 0

Decode(code) == CASE code = 1 -> "sale" [] code = 2 -> "delivery" [] OTHER -> "other"

Render(stream) ==
    {<<i, stream[i].kind, stream[i].value, IF i = 1 THEN 0 ELSE stream[i - 1].value>> :
        i \in {n \in 1..Len(stream) : stream[n].kind \in {"sale", "delivery"}}}

Init == /\ ledger \in Streams
        /\ scan = <<>>

Next ==
    /\ Len(scan) < Len(ledger)
    /\ LET row == ledger[Len(scan) + 1] IN
        scan' = Append(scan, [kind |-> Decode(Encode(row.kind)), value |-> row.value])
    /\ UNCHANGED ledger

Spec == Init /\ [][Next]_vars
SameReport == Len(scan) = Len(ledger) => Render(scan) = Render(ledger)
====
