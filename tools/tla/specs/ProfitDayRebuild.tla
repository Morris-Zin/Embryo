---------------------------- MODULE ProfitDayRebuild ----------------------------
(*
TLA+ abstraction of ADR 0001 three-transaction dirty-day profit rebuild in
backend-rust/crates/khitmee-profit/src/scheduler.rs::rebuild_claimed_day().

Action to implementation mapping:
  MarkDirty      invoice/repost trigger incrementing dirty_generation on a day
  Claim          Tx 1 claiming a dirty day with a fresh claim_token lease
  TakeSnapshot   Tx 2 REPEATABLE READ consistent snapshot observing dirtyGen
  ExpireClaim    claim lease expiring before Tx 3 commits, allowing re-claim
  Publish        Tx 3 FOR UPDATE conditional CAS checking claim_token and
                 marking the day clean only if dirty_generation matches the
                 snapshotted generation
  AbortStale     worker aborting when its claim token or lease is superseded
*)
EXTENDS Naturals, FiniteSets

CONSTANTS Workers, MaxGen, MaxClaims, CheckCas

NoWorker == "no-worker"

VARIABLES
    dirtyGen,
    builtGen,
    status,
    claimToken,
    claimWorker,
    workerState,
    workerSnapGen,
    workerToken

vars == <<dirtyGen, builtGen, status, claimToken, claimWorker, workerState, workerSnapGen, workerToken>>

TypeOK ==
    /\ dirtyGen \in 1..MaxGen
    /\ builtGen \in 0..MaxGen
    /\ status \in {"dirty", "claimed", "clean"}
    /\ claimToken \in 0..MaxClaims
    /\ claimWorker \in Workers \cup {NoWorker}
    /\ workerState \in [Workers -> {"idle", "claimed", "snapshotted"}]
    /\ workerSnapGen \in [Workers -> 0..MaxGen]
    /\ workerToken \in [Workers -> 0..MaxClaims]

Init ==
    /\ dirtyGen = 1
    /\ builtGen = 0
    /\ status = "dirty"
    /\ claimToken = 0
    /\ claimWorker = NoWorker
    /\ workerState = [w \in Workers |-> "idle"]
    /\ workerSnapGen = [w \in Workers |-> 0]
    /\ workerToken = [w \in Workers |-> 0]

MarkDirty ==
    /\ dirtyGen < MaxGen
    /\ dirtyGen' = dirtyGen + 1
    /\ status' = IF status = "claimed" THEN "claimed" ELSE "dirty"
    /\ UNCHANGED <<builtGen, claimToken, claimWorker, workerState, workerSnapGen, workerToken>>

Claim(w) ==
    LET nextTok == claimToken + 1 IN
    /\ status = "dirty"
    /\ workerState[w] = "idle"
    /\ claimToken < MaxClaims
    /\ status' = "claimed"
    /\ claimToken' = nextTok
    /\ claimWorker' = w
    /\ workerState' = [workerState EXCEPT ![w] = "claimed"]
    /\ workerToken' = [workerToken EXCEPT ![w] = nextTok]
    /\ UNCHANGED <<dirtyGen, builtGen, workerSnapGen>>

TakeSnapshot(w) ==
    /\ workerState[w] = "claimed"
    /\ workerSnapGen' = [workerSnapGen EXCEPT ![w] = dirtyGen]
    /\ workerState' = [workerState EXCEPT ![w] = "snapshotted"]
    /\ UNCHANGED <<dirtyGen, builtGen, status, claimToken, claimWorker, workerToken>>

ExpireClaim ==
    /\ status = "claimed"
    /\ status' = "dirty"
    /\ claimWorker' = NoWorker
    /\ UNCHANGED <<dirtyGen, builtGen, claimToken, workerState, workerSnapGen, workerToken>>

Publish(w) ==
    /\ workerState[w] = "snapshotted"
    /\ IF CheckCas
       THEN status = "claimed" /\ claimWorker = w /\ workerToken[w] = claimToken
       ELSE TRUE
    /\ builtGen' = workerSnapGen[w]
    /\ status' =
        IF CheckCas
        THEN (IF dirtyGen = workerSnapGen[w] THEN "clean" ELSE "dirty")
        ELSE "clean"
    /\ claimWorker' = NoWorker
    /\ workerState' = [workerState EXCEPT ![w] = "idle"]
    /\ workerSnapGen' = [workerSnapGen EXCEPT ![w] = 0]
    /\ workerToken' = [workerToken EXCEPT ![w] = 0]
    /\ UNCHANGED <<dirtyGen, claimToken>>

AbortStale(w) ==
    /\ workerState[w] \in {"claimed", "snapshotted"}
    /\ ~(status = "claimed" /\ claimWorker = w /\ workerToken[w] = claimToken)
    /\ workerState' = [workerState EXCEPT ![w] = "idle"]
    /\ workerSnapGen' = [workerSnapGen EXCEPT ![w] = 0]
    /\ workerToken' = [workerToken EXCEPT ![w] = 0]
    /\ UNCHANGED <<dirtyGen, builtGen, status, claimToken, claimWorker>>

Next ==
    \/ MarkDirty
    \/ ExpireClaim
    \/ \E w \in Workers:
        \/ Claim(w)
        \/ TakeSnapshot(w)
        \/ Publish(w)
        \/ AbortStale(w)

Spec == Init /\ [][Next]_vars

CleanMatchesLatestDirty ==
    (status = "clean") => (builtGen = dirtyGen)

BuiltNeverExceedsDirty ==
    builtGen <= dirtyGen

=============================================================================
