---- MODULE ProjectionKernelLifetime ----
CONSTANT KeepChildUntilFinish
VARIABLES phase, child
vars == <<phase, child>>

Init ==
    /\ phase = "idle"
    /\ child = FALSE

Begin ==
    /\ phase = "idle"
    /\ phase' = "validate"
    /\ UNCHANGED child

StartCalculation ==
    /\ phase = "validate"
    /\ phase' = "calculate"
    /\ child' = TRUE

FinishCalculation ==
    /\ phase = "calculate"
    /\ phase' = "publish"
    /\ child' = KeepChildUntilFinish

Finish ==
    /\ phase # "idle"
    /\ phase' = "idle"
    /\ child' = FALSE

Next == Begin \/ StartCalculation \/ FinishCalculation \/ Finish
Spec == Init /\ [][Next]_vars
ChildLimitedToCalculation == child = (phase = "calculate")
====
