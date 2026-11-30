---- MODULE CsvWriteback ----
EXTENDS Naturals, Sequences

CONSTANTS Body, PageBytes, SkipSync
ASSUME PageBytes > 0
SampleBody == <<"a", "b", "c", "d", "e">>

VARIABLES encoded, written, durable, advised, phase
vars == <<encoded, written, durable, advised, phase>>

Init ==
    /\ encoded = <<>>
    /\ written = <<>>
    /\ durable = <<>>
    /\ advised = 0
    /\ phase = "open"

Encode ==
    /\ phase = "open"
    /\ Len(encoded) < Len(Body)
    /\ encoded' = Append(encoded, Body[Len(encoded) + 1])
    /\ UNCHANGED <<written, durable, advised, phase>>

Flush ==
    /\ phase = "open"
    /\ written # encoded
    /\ written' = encoded
    /\ UNCHANGED <<encoded, durable, advised, phase>>

Sync ==
    /\ phase = "open"
    /\ durable # written
    /\ durable' = written
    /\ UNCHANGED <<encoded, written, advised, phase>>

Advise ==
    LET end == Len(written) - (Len(written) % PageBytes) IN
    /\ phase = "open"
    /\ advised < end
    /\ SkipSync \/ end <= Len(durable)
    /\ advised' = end
    /\ UNCHANGED <<encoded, written, durable, phase>>

Abort ==
    /\ phase = "open"
    /\ phase' = "aborted"
    /\ UNCHANGED <<encoded, written, durable, advised>>

Publish ==
    /\ phase = "open"
    /\ encoded = Body
    /\ written' = encoded
    /\ phase' = "published"
    /\ UNCHANGED <<encoded, durable, advised>>

Next == Encode \/ Flush \/ Sync \/ Advise \/ Abort \/ Publish
Spec == Init /\ [][Next]_vars

AdvisedOnlySyncedPages ==
    /\ advised % PageBytes = 0
    /\ advised <= Len(durable)
    /\ SubSeq(durable, 1, advised) = SubSeq(Body, 1, advised)

PublishedExact == phase = "published" => written = Body
====
