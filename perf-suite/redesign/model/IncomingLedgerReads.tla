---- MODULE IncomingLedgerReads ----
EXTENDS Naturals

CONSTANT Safety
VARIABLES fresh, actor, cutoff, unique, hit
vars == <<fresh, actor, cutoff, unique, hit>>

Init ==
    /\ fresh = TRUE
    /\ actor = TRUE
    /\ cutoff = TRUE
    /\ unique \in BOOLEAN
    /\ hit = "pending"

Change ==
    /\ hit = "pending"
    /\ \/ /\ fresh
          /\ fresh' = FALSE
          /\ UNCHANGED <<actor, cutoff>>
       \/ /\ actor
          /\ actor' = FALSE
          /\ UNCHANGED <<fresh, cutoff>>
       \/ /\ cutoff
          /\ cutoff' = FALSE
          /\ UNCHANGED <<fresh, actor>>
    /\ UNCHANGED <<unique, hit>>

Read ==
    /\ hit = "pending"
    /\ hit' = IF (fresh \/ Safety = "stale") /\ actor /\ cutoff
                 /\ (unique \/ Safety = "tie")
              THEN "batched" ELSE "native"
    /\ UNCHANGED <<fresh, actor, cutoff, unique>>

Spec == Init /\ [][Change \/ Read]_vars
SameRead == hit = "batched" => fresh /\ actor /\ cutoff /\ unique
====
