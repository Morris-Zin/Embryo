---- MODULE ItemDocumentBatch ----
EXTENDS Naturals, Sequences, TLC

CONSTANTS ReuseStaleRows, BypassNativePermission, AcceptAmbiguousRows
VARIABLES master, view, phase, allowed, batch, result, visited, published
vars == <<master, view, phase, allowed, batch, result, visited, published>>

Keys == 1..2
Kinds == {"parent", "child"}
Versioned(version, key, kind) == <<version, key, kind>>
EmptyBatch == [valid |-> FALSE, version |-> 0]
EmptyResult == [actual |-> <<>>, native |-> <<>>]

Init ==
    /\ master = 0
    /\ view = 0
    /\ phase = "idle"
    /\ allowed = {}
    /\ batch = EmptyBatch
    /\ result = EmptyResult
    /\ visited = <<>>
    /\ published = {}

Start(auth) ==
    /\ phase = "idle"
    /\ view' = master
    /\ phase' = "reading"
    /\ allowed' = auth
    /\ visited' = <<>>
    /\ published' = {}
    /\ UNCHANGED <<master, batch, result>>

ConcurrentWrite ==
    /\ master = 0
    /\ master' = 1
    /\ UNCHANGED <<view, phase, allowed, batch, result, visited, published>>

Capture ==
    /\ phase = "reading" /\ ~batch.valid
    /\ batch' = [valid |-> TRUE, version |-> view]
    /\ UNCHANGED <<master, view, phase, allowed, result, visited, published>>

LocalWrite ==
    /\ phase = "reading" /\ view < 2
    /\ view' = 2
    /\ batch' = IF ReuseStaleRows THEN batch ELSE EmptyBatch
    /\ UNCHANGED <<master, phase, allowed, result, visited, published>>

Load(k, kind, cached, exact) ==
    /\ phase = "reading" /\ Len(visited) = k - 1
    /\ LET native == IF cached THEN Versioned(3, k, kind) ELSE Versioned(view, k, kind)
           prepared == Versioned(batch.version, IF exact THEN k ELSE 3 - k, kind)
           useBatch == batch.valid /\ ~cached /\ (exact \/ AcceptAmbiguousRows)
       IN result' = [actual |-> IF useBatch THEN prepared ELSE native, native |-> native]
    /\ visited' = Append(visited, k)
    /\ phase' = IF k \in allowed \/ BypassNativePermission THEN "reading" ELSE "denied"
    /\ published' = IF k \in allowed \/ BypassNativePermission THEN published \cup {k}
                    ELSE published
    /\ UNCHANGED <<master, view, allowed, batch>>

Boundary ==
    /\ phase # "idle"
    /\ phase' = "idle"
    /\ batch' = IF ReuseStaleRows THEN batch ELSE EmptyBatch
    /\ UNCHANGED <<master, view, allowed, result, visited, published>>

Next ==
    \/ \E auth \in SUBSET Keys: Start(auth)
    \/ ConcurrentWrite \/ Capture \/ LocalWrite \/ Boundary
    \/ \E k \in Keys, kind \in Kinds, cached \in BOOLEAN, exact \in BOOLEAN:
           Load(k, kind, cached, exact)

Spec == Init /\ [][Next]_vars
ReadsMatchNative == result.actual = result.native
NativePermission == published \subseteq allowed
NativeOrder == visited = SubSeq(<<1, 2>>, 1, Len(visited))
====
