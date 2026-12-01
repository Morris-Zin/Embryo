---- MODULE ProjectedBinWriterScope ----
CONSTANT WrapWholeRequest
VARIABLES request, phase, transferBinding, saleBinding
vars == <<request, phase, transferBinding, saleBinding>>

Init ==
    /\ request = "none"
    /\ phase = "idle"
    /\ transferBinding = "unloaded"
    /\ saleBinding = "unloaded"

Start(kind) ==
    /\ phase = "idle"
    /\ request' = kind
    /\ phase' = "import"
    /\ UNCHANGED <<transferBinding, saleBinding>>

LoadTransfer ==
    /\ phase = "import"
    /\ phase' = "build"
    /\ transferBinding' =
        IF transferBinding # "unloaded" THEN transferBinding
        ELSE IF WrapWholeRequest /\ request = "sale" THEN "probe" ELSE "native"
    /\ UNCHANGED <<request, saleBinding>>

BuildWriter ==
    /\ phase = "build"
    /\ phase' = "execute"
    /\ saleBinding' = IF request = "sale" THEN "probe" ELSE "unloaded"
    /\ UNCHANGED <<request, transferBinding>>

Finish ==
    /\ phase = "execute"
    /\ phase' = "idle"
    /\ request' = "none"
    /\ saleBinding' = "unloaded"
    /\ UNCHANGED transferBinding

Next == (\E kind \in {"sale", "transfer"} : Start(kind))
        \/ LoadTransfer \/ BuildWriter \/ Finish
Spec == Init /\ [][Next]_vars

NativeTransfer == phase = "execute" /\ request = "transfer" => transferBinding = "native"
SaleOnlyBinding == saleBinding = "probe" => phase = "execute" /\ request = "sale"
====
