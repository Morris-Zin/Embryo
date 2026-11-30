-------------------------- MODULE ExportLedgerSnapshot --------------------------
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS LiveScan, AliasCoordinates

VARIABLES source, fixed, scanned, phase, readKeys
vars == <<source, fixed, scanned, phase, readKeys>>

Keys == {"sale-a", "sale-b"}
Pairs == {"bin-a", "bin-b"}
Origin == [pair |-> "bin-a", key |-> "receipt", timestamp |-> 1, value |-> 10]
SaleA == [pair |-> "bin-a", key |-> "sale-a", timestamp |-> 2, value |-> 6]
SaleB == [pair |-> "bin-b", key |-> "sale-b", timestamp |-> 1, value |-> 8]
Reposted == [Origin EXCEPT !.value = 9]
First == <<Origin, SaleA, SaleB>>
NextSource == <<Reposted, SaleA, SaleB>>
TiedA == [SaleA EXCEPT !.key = "amendment", !.value = 4]
WithTie == <<Origin, SaleA, TiedA, SaleB>>
Deferred == [native |-> TRUE, value |-> 0, prior |-> 0, hasPrior |-> FALSE]

ScanFrom == IF LiveScan THEN source ELSE fixed

Latest(indices) == CHOOSE n \in indices : \A i \in indices : n >= i

Coordinate(pair) ==
    IF pair = "bin-a" \/ AliasCoordinates THEN 1 ELSE 2

Lookup(ledger, pair, key, indexed) ==
    LET positions == {i \in 1..Len(ledger) :
            IF indexed THEN Coordinate(ledger[i].pair) = Coordinate(pair)
            ELSE ledger[i].pair = pair}
        matches == {i \in positions : ledger[i].key = key}
    IN IF \E i, j \in positions : i # j /\ ledger[i].timestamp = ledger[j].timestamp
       THEN Deferred
       ELSE IF matches = {} THEN Deferred
       ELSE LET match == Latest(matches)
                previous == {i \in positions : i < match}
            IN [native |-> FALSE,
                value |-> ledger[match].value,
                prior |-> IF previous = {} THEN 0 ELSE ledger[Latest(previous)].value,
                hasPrior |-> previous # {}]

Init ==
    /\ source = First
    /\ fixed = <<>>
    /\ scanned = <<>>
    /\ phase = "idle"
    /\ readKeys = {}

Begin ==
    /\ phase = "idle"
    /\ phase' = "building"
    /\ fixed' = source
    /\ UNCHANGED <<source, scanned, readKeys>>

Repost ==
    /\ source = First
    /\ source' = NextSource
    /\ UNCHANGED <<fixed, scanned, phase, readKeys>>

InsertTiedMovement ==
    /\ source = First
    /\ source' = WithTie
    /\ UNCHANGED <<fixed, scanned, phase, readKeys>>

Scan ==
    /\ phase = "building"
    /\ Len(scanned) < Len(fixed)
    /\ scanned' = Append(scanned, ScanFrom[Len(scanned) + 1])
    /\ UNCHANGED <<source, fixed, phase, readKeys>>

Publish ==
    /\ phase = "building"
    /\ Len(scanned) = Len(fixed)
    /\ phase' = "ready"
    /\ UNCHANGED <<source, fixed, scanned, readKeys>>

Find(pair, key) ==
    /\ phase = "ready"
    /\ <<pair, key>> \notin readKeys
    /\ readKeys' = readKeys \cup {<<pair, key>>}
    /\ UNCHANGED <<source, fixed, scanned, phase>>

Close ==
    /\ phase \in {"building", "ready"}
    /\ phase' = "idle"
    /\ fixed' = <<>>
    /\ scanned' = <<>>
    /\ readKeys' = {}
    /\ UNCHANGED source

Next ==
    \/ Begin \/ Repost \/ InsertTiedMovement \/ Scan \/ Publish \/ Close
    \/ \E p \in Pairs, k \in Keys : Find(p, k)
Spec == Init /\ [][Next]_vars

PublishedMatchesSnapshot ==
    \A pair \in Pairs, key \in Keys :
        <<pair, key>> \in readKeys =>
            Lookup(scanned, pair, key, TRUE) = Lookup(fixed, pair, key, FALSE)

SafeLifetime ==
    /\ (readKeys # {} => phase = "ready")
    /\ (phase = "ready" => Len(scanned) = Len(fixed))
    /\ (phase = "idle" => scanned = <<>> /\ fixed = <<>>)
=============================================================================
