---- MODULE CompiledFields ----
EXTENDS Naturals

CONSTANTS ReuseValues, RunIneligible, RetryException
VARIABLES values, metadata, entryValues, entryMetadata, eligible, error, phase,
          attempted, effectCount, result, expected
vars == <<values, metadata, entryValues, entryMetadata, eligible, error, phase,
          attempted, effectCount, result, expected>>

Init ==
    /\ values = 0 /\ metadata = 0
    /\ entryValues = 0 /\ entryMetadata = 0
    /\ eligible = FALSE /\ error = FALSE /\ phase = "idle"
    /\ attempted = "none" /\ effectCount = 0
    /\ result = <<>> /\ expected = <<>>

Enter(allowed, invalidValue) ==
    /\ phase = "idle"
    /\ eligible' = allowed /\ error' = invalidValue
    /\ entryValues' = values /\ entryMetadata' = metadata
    /\ phase' = "ready"
    /\ UNCHANGED <<values, metadata, attempted, effectCount, result, expected>>

ReviseValues ==
    /\ phase \in {"idle", "ready"} /\ values < 2
    /\ values' = values + 1
    /\ UNCHANGED <<metadata, entryValues, entryMetadata, eligible, error, phase,
                   attempted, effectCount, result, expected>>

ReviseMetadata ==
    /\ phase \in {"idle", "ready"} /\ metadata < 2
    /\ metadata' = metadata + 1
    /\ UNCHANGED <<values, entryValues, entryMetadata, eligible, error, phase,
                   attempted, effectCount, result, expected>>

Normalize ==
    /\ phase = "ready"
    /\ attempted' = IF eligible \/ RunIneligible THEN "compiled" ELSE "native"
    /\ effectCount' = IF attempted' = "compiled" /\ error /\ RetryException THEN 2 ELSE 1
    /\ expected' = <<values, metadata, error>>
    /\ result' = IF attempted' = "compiled" /\ ReuseValues
                 THEN <<entryValues, entryMetadata, error>>
                 ELSE expected'
    /\ phase' = "done"
    /\ UNCHANGED <<values, metadata, entryValues, entryMetadata, eligible, error>>

Next == (\E allowed, invalidValue \in BOOLEAN : Enter(allowed, invalidValue))
        \/ ReviseValues \/ ReviseMetadata \/ Normalize
        \/ (phase = "done" /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars
LiveValues == result = expected
NativeOnIneligible == attempted = "compiled" => eligible
OneAttempt == effectCount <= 1
====
