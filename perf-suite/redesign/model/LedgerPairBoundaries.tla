---- MODULE LedgerPairBoundaries ----
EXTENDS Naturals, Sequences

CONSTANT SkipNonReport

Spellings == {"A", "a", "B"}
Collation(s) == IF s \in {"A", "a"} THEN 1 ELSE 2
Row == [spelling: Spellings, report: BOOLEAN]
Sorted(stream) ==
    \A i \in 1..(Len(stream) - 1) :
        Collation(stream[i].spelling) <= Collation(stream[i + 1].spelling)
Streams == {s \in [1..3 -> Row] : Sorted(s)}

IsAlias(a, b) == a # b /\ Collation(a) = Collation(b)
NativeAlias(stream) ==
    \E i, j \in 1..Len(stream) :
        IsAlias(stream[i].spelling, stream[j].spelling)

VARIABLES ledger, cursor, preceding, boundaries, phase
vars == <<ledger, cursor, preceding, boundaries, phase>>

Init ==
    /\ ledger \in Streams
    /\ cursor = 1
    /\ preceding = ""
    /\ boundaries = {}
    /\ phase = "scan"

Read ==
    /\ phase = "scan"
    /\ cursor <= Len(ledger)
    /\ LET row == ledger[cursor] IN
        IF SkipNonReport /\ ~row.report
        THEN UNCHANGED <<preceding, boundaries>>
        ELSE /\ preceding' = row.spelling
             /\ boundaries' =
                IF preceding \in Spellings /\ preceding # row.spelling
                THEN boundaries \cup {<<preceding, row.spelling>>}
                ELSE boundaries
    /\ cursor' = cursor + 1
    /\ UNCHANGED <<ledger, phase>>

Finish ==
    /\ phase = "scan"
    /\ cursor > Len(ledger)
    /\ phase' = IF \E p \in boundaries : IsAlias(p[1], p[2])
                THEN "native" ELSE "indexed"
    /\ UNCHANGED <<ledger, cursor, preceding, boundaries>>

Spec == Init /\ [][Read \/ Finish]_vars
ComparableWithNative == phase # "scan" => ((phase = "native") = NativeAlias(ledger))
====
