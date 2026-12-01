----------------------------- MODULE BackgroundPosting -----------------------------
(*
TLA+ abstraction of ADR 0008 background posting in
apps/khitmee_ops/khitmee_ops/api/sale_posting.py.

Action to implementation mapping:
  initial pending rows and wakeups      accept() and _wake()
  Dispatch                              dispatch_pending_sales()
  DuplicateDelivery/LoseWake            duplicate or lost queue delivery of the wake-up
  Claim                                 _claim(): lock row, increment attempts, persist fence token/lease
  Post                                  _post(): refetch locked row, fence on status/token/lease, bind invoice,
                                        mark posted, and commit atomically
  CrashBeforeCommit                     worker death before _post()'s commit; the claim remains until expiry
  RecordTransientFailure/BackoffElapsed _record_failure() scheduling a bounded retry
  ExpireLease                           claim_until passing before recovery is allowed
  EscalateExhausted                     _claim()/_record_failure() moving exhausted work to needs_review
  DropStale                             a duplicate/stale delivery observing that its fence no longer matches

The model uses one accepted sale, two workers, and three attempts so TLC can exhaustively check the
claim/fence/retry/recovery interleavings quickly. Time is abstracted: expiry and backoff are actions,
not clocks. Row locking and commit are atomic actions. In the no-fence mutation the stale-commit guard
is deliberately omitted, so an already superseded delivery can commit again.
*)
EXTENDS Naturals, FiniteSets

CONSTANTS Sales, Workers, MaxAttempts, FenceCheck, RecoverExpired

NoSale == "no-sale"
NoWorker == "no-worker"
ActiveStatuses == {"pending", "posting"}
TerminalStatuses == {"posted", "needs_review"}

VARIABLES
    status,        \* sale -> pending, posting, posted, or needs_review
    attempts,      \* sale -> durable attempt count; the attempt number abstracts the fence token
    claimant,      \* sale -> worker owning the current claim, or NoWorker
    leaseExpired,  \* sale -> whether claim_until has passed
    cooldown,      \* sale -> retry backoff has not elapsed
    wakeups,       \* sale -> bounded count of undelivered wake-ups (queue loss/duplication)
    postedCount,   \* sale -> physical invoice commits observed by the environment
    pc,            \* worker -> idle or working
    workerSale,    \* worker -> assigned sale or NoSale
    workerToken    \* worker -> fence token captured by Claim

saleVars == <<status, attempts, claimant, leaseExpired, cooldown, wakeups, postedCount>>
workerVars == <<pc, workerSale, workerToken>>
vars == <<saleVars, workerVars>>

TypeOK ==
    /\ status \in [Sales -> {"pending", "posting", "posted", "needs_review"}]
    /\ attempts \in [Sales -> 0..MaxAttempts]
    /\ claimant \in [Sales -> Workers \cup {NoWorker}]
    /\ leaseExpired \in [Sales -> BOOLEAN]
    /\ cooldown \in [Sales -> BOOLEAN]
    /\ wakeups \in [Sales -> 0..2]
    /\ postedCount \in [Sales -> 0..2]
    /\ pc \in [Workers -> {"idle", "working"}]
    /\ workerSale \in [Workers -> Sales \cup {NoSale}]
    /\ workerToken \in [Workers -> 0..MaxAttempts]

Init ==
    /\ status = [s \in Sales |-> "pending"]
    /\ attempts = [s \in Sales |-> 0]
    /\ claimant = [s \in Sales |-> NoWorker]
    /\ leaseExpired = [s \in Sales |-> FALSE]
    /\ cooldown = [s \in Sales |-> FALSE]
    /\ wakeups = [s \in Sales |-> 1]
    /\ postedCount = [s \in Sales |-> 0]
    /\ pc = [w \in Workers |-> "idle"]
    /\ workerSale = [w \in Workers |-> NoSale]
    /\ workerToken = [w \in Workers |-> 0]

RecoverableNow(s) ==
    \/ (status[s] = "pending" /\ ~cooldown[s])
    \/ (status[s] = "posting" /\ leaseExpired[s] /\ RecoverExpired)

ValidAttempt(w) ==
    IF workerSale[w] = NoSale
    THEN FALSE
    ELSE LET s == workerSale[w] IN
        /\ status[s] = "posting"
        /\ claimant[s] = w
        /\ workerToken[w] = attempts[s]
        /\ ~leaseExpired[s]

Claim(w, s) ==
    LET nextAttempt == attempts[s] + 1 IN
    /\ pc[w] = "idle"
    /\ wakeups[s] > 0
    /\ RecoverableNow(s)
    /\ attempts[s] < MaxAttempts
    /\ status' = [status EXCEPT ![s] = "posting"]
    /\ attempts' = [attempts EXCEPT ![s] = nextAttempt]
    /\ claimant' = [claimant EXCEPT ![s] = w]
    /\ leaseExpired' = [leaseExpired EXCEPT ![s] = FALSE]
    /\ cooldown' = [cooldown EXCEPT ![s] = FALSE]
    /\ wakeups' = [wakeups EXCEPT ![s] = wakeups[s] - 1]
    /\ pc' = [pc EXCEPT ![w] = "working"]
    /\ workerSale' = [workerSale EXCEPT ![w] = s]
    /\ workerToken' = [workerToken EXCEPT ![w] = nextAttempt]
    /\ UNCHANGED postedCount

Post(w) ==
    IF workerSale[w] = NoSale
    THEN FALSE
    ELSE LET s == workerSale[w] IN
        /\ pc[w] = "working"
        /\ postedCount[s] < 2
        /\ IF FenceCheck THEN ValidAttempt(w) ELSE TRUE
        /\ status' = [status EXCEPT ![s] = "posted"]
        /\ claimant' = [claimant EXCEPT ![s] = NoWorker]
        /\ leaseExpired' = [leaseExpired EXCEPT ![s] = FALSE]
        /\ cooldown' = [cooldown EXCEPT ![s] = FALSE]
        /\ postedCount' = [postedCount EXCEPT ![s] = postedCount[s] + 1]
        /\ pc' = [pc EXCEPT ![w] = "idle"]
        /\ workerSale' = [workerSale EXCEPT ![w] = NoSale]
        /\ workerToken' = [workerToken EXCEPT ![w] = 0]
        /\ UNCHANGED <<attempts, wakeups>>

CrashBeforeCommit(w) ==
    IF workerSale[w] = NoSale
    THEN FALSE
    ELSE
        /\ pc[w] = "working"
        /\ pc' = [pc EXCEPT ![w] = "idle"]
        /\ workerSale' = [workerSale EXCEPT ![w] = NoSale]
        /\ workerToken' = [workerToken EXCEPT ![w] = 0]
        /\ UNCHANGED saleVars

RecordTransientFailure(w) ==
    IF workerSale[w] = NoSale
    THEN FALSE
    ELSE LET s == workerSale[w] IN
        /\ pc[w] = "working"
        /\ ValidAttempt(w)
        /\ status' = [status EXCEPT ![s] = "pending"]
        /\ claimant' = [claimant EXCEPT ![s] = NoWorker]
        /\ leaseExpired' = [leaseExpired EXCEPT ![s] = FALSE]
        /\ cooldown' = [cooldown EXCEPT ![s] = TRUE]
        /\ pc' = [pc EXCEPT ![w] = "idle"]
        /\ workerSale' = [workerSale EXCEPT ![w] = NoSale]
        /\ workerToken' = [workerToken EXCEPT ![w] = 0]
        /\ UNCHANGED <<attempts, wakeups, postedCount>>

BackoffElapsed(s) ==
    /\ status[s] = "pending"
    /\ cooldown[s]
    /\ cooldown' = [cooldown EXCEPT ![s] = FALSE]
    /\ UNCHANGED <<status, attempts, claimant, leaseExpired, wakeups, postedCount, workerVars>>

ExpireLease(s) ==
    /\ status[s] = "posting"
    /\ ~leaseExpired[s]
    /\ leaseExpired' = [leaseExpired EXCEPT ![s] = TRUE]
    /\ UNCHANGED <<status, attempts, claimant, cooldown, wakeups, postedCount, workerVars>>

Dispatch(s) ==
    /\ RecoverableNow(s)
    /\ attempts[s] < MaxAttempts
    /\ wakeups[s] = 0
    /\ wakeups' = [wakeups EXCEPT ![s] = 1]
    /\ UNCHANGED <<status, attempts, claimant, leaseExpired, cooldown, postedCount, workerVars>>

DuplicateDelivery(s) ==
    /\ status[s] \in ActiveStatuses
    /\ wakeups[s] = 1
    /\ wakeups' = [wakeups EXCEPT ![s] = 2]
    /\ UNCHANGED <<status, attempts, claimant, leaseExpired, cooldown, postedCount, workerVars>>

LoseWake(s) ==
    /\ wakeups[s] > 0
    /\ wakeups' = [wakeups EXCEPT ![s] = 0]
    /\ UNCHANGED <<status, attempts, claimant, leaseExpired, cooldown, postedCount, workerVars>>

EscalateExhausted(s) ==
    /\ RecoverableNow(s)
    /\ attempts[s] >= MaxAttempts
    /\ status' = [status EXCEPT ![s] = "needs_review"]
    /\ claimant' = [claimant EXCEPT ![s] = NoWorker]
    /\ leaseExpired' = [leaseExpired EXCEPT ![s] = FALSE]
    /\ cooldown' = [cooldown EXCEPT ![s] = FALSE]
    /\ wakeups' = [wakeups EXCEPT ![s] = 0]
    /\ UNCHANGED <<attempts, postedCount, workerVars>>

DropStale(w) ==
    IF workerSale[w] = NoSale
    THEN FALSE
    ELSE
        /\ pc[w] = "working"
        /\ ~ValidAttempt(w)
        /\ pc' = [pc EXCEPT ![w] = "idle"]
        /\ workerSale' = [workerSale EXCEPT ![w] = NoSale]
        /\ workerToken' = [workerToken EXCEPT ![w] = 0]
        /\ UNCHANGED saleVars

ClaimAction(w) == \E s \in Sales: Claim(w, s)

Next ==
    \/ \E w \in Workers, s \in Sales: Claim(w, s)
    \/ \E w \in Workers: Post(w)
    \/ \E w \in Workers: CrashBeforeCommit(w)
    \/ \E w \in Workers: RecordTransientFailure(w)
    \/ \E w \in Workers: DropStale(w)
    \/ \E s \in Sales: BackoffElapsed(s)
    \/ \E s \in Sales: ExpireLease(s)
    \/ \E s \in Sales: Dispatch(s)
    \/ \E s \in Sales: DuplicateDelivery(s)
    \/ \E s \in Sales: LoseWake(s)
    \/ \E s \in Sales: EscalateExhausted(s)

Fairness ==
    /\ \A w \in Workers: SF_vars(ClaimAction(w))
    /\ \A w \in Workers: SF_vars(Post(w))
    /\ \A w \in Workers: SF_vars(DropStale(w))
    /\ \A s \in Sales: SF_vars(BackoffElapsed(s))
    /\ \A s \in Sales: SF_vars(ExpireLease(s))
    /\ \A s \in Sales: SF_vars(Dispatch(s))
    /\ \A s \in Sales: SF_vars(EscalateExhausted(s))

Spec == Init /\ [][Next]_vars /\ Fairness

NoDoublePost == \A s \in Sales: postedCount[s] <= 1

EventuallyPostedOrReview == \A s \in Sales: <>(status[s] \in TerminalStatuses)

=============================================================================
