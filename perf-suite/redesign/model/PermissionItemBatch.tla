---- MODULE PermissionItemBatch ----
EXTENDS Naturals

CONSTANTS RespectEpoch, RecheckPermission
VARIABLES owner, grant, epoch, phase, cachedOwner, cachedEpoch, approved
vars == <<owner, grant, epoch, phase, cachedOwner, cachedEpoch, approved>>

Init ==
    /\ owner = FALSE
    /\ grant = TRUE
    /\ epoch = 0
    /\ phase = "new"
    /\ cachedOwner = FALSE
    /\ cachedEpoch = 0
    /\ approved = FALSE

Load ==
    /\ phase = "new"
    /\ cachedOwner' = owner
    /\ cachedEpoch' = epoch
    /\ phase' = "loaded"
    /\ UNCHANGED <<owner, grant, epoch, approved>>

ChangeOwner ==
    /\ phase # "done"
    /\ epoch < 2
    /\ owner' = ~owner
    /\ epoch' = epoch + 1
    /\ UNCHANGED <<grant, phase, cachedOwner, cachedEpoch, approved>>

ChangeGrant ==
    /\ phase # "done"
    /\ grant' = ~grant
    /\ UNCHANGED <<owner, epoch, phase, cachedOwner, cachedEpoch, approved>>

Check ==
    /\ phase = "loaded"
    /\ phase' = "done"
    /\ LET suppliedOwner == IF RespectEpoch /\ cachedEpoch # epoch THEN owner ELSE cachedOwner
       IN approved' = IF RecheckPermission THEN suppliedOwner /\ grant ELSE TRUE
    /\ UNCHANGED <<owner, grant, epoch, cachedOwner, cachedEpoch>>

Next == Load \/ ChangeOwner \/ ChangeGrant \/ Check
Spec == Init /\ [][Next]_vars
NativeDecision == phase = "done" => approved = (owner /\ grant)
====
