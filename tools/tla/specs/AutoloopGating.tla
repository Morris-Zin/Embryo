----------------------------- MODULE AutoloopGating -----------------------------
(*
TLA+ abstraction of Autoloop merge/label gating in
.github/workflows/autoloop-gate.yml, .github/workflows/verify-rule-edit.yml,
tools/autoloop/cli.py, tools/autoloop/guard.py, and tools/verify/rule_edit.py.
*)
EXTENDS Naturals

CONSTANTS MaxPush, MaxRuns, AutoContract, OwnerBypass, PublishRecheck, RetractOnUnlabel,
          MergeTimeRecheck, RequireGreen, ForceEnrolled, ForceCritical

VARIABLES head, critical, enrolled, labelEpoch, runs, green, autoEnabled, mergedSha, mergedBy

Labels == {"owner", "rule", "auto"}
PushIds == 1..MaxPush
RunIds == 1..MaxRuns
CriticalChoices == IF ForceCritical THEN {TRUE} ELSE BOOLEAN
EnrolledChoices == IF ForceEnrolled THEN {TRUE} ELSE BOOLEAN

NoRun ==
    [ state |-> "free", sha |-> 0,
      snapOwner |-> FALSE, snapRule |-> FALSE, snapAuto |-> FALSE,
      reqOwner |-> FALSE, reqRule |-> FALSE, reqAuto |-> FALSE,
      valHead |-> 0, valOwner |-> 0, valRule |-> 0, valAuto |-> 0 ]

NoGreen ==
    [ valid |-> FALSE, valHead |-> 0,
      reqOwner |-> FALSE, reqRule |-> FALSE, reqAuto |-> FALSE,
      valOwner |-> 0, valRule |-> 0, valAuto |-> 0 ]

vars == <<head, critical, enrolled, labelEpoch, runs, green, autoEnabled, mergedSha, mergedBy>>

Init ==
    /\ head = 0
    /\ critical = [p \in PushIds |-> FALSE]
    /\ enrolled = [p \in PushIds |-> FALSE]
    /\ labelEpoch = [l \in Labels |-> 0]
    /\ runs = [r \in RunIds |-> NoRun]
    /\ green = [p \in PushIds |-> NoGreen]
    /\ autoEnabled = FALSE
    /\ mergedSha = 0
    /\ mergedBy = "none"

Fresh(label, p) == labelEpoch[label] = p

Push ==
    /\ mergedSha = 0
    /\ head < MaxPush
    /\ \E c \in CriticalChoices, e \in EnrolledChoices:
        LET p == head + 1 IN
        /\ head' = p
        /\ critical' = [critical EXCEPT ![p] = c]
        /\ enrolled' = [enrolled EXCEPT ![p] = e]
        /\ UNCHANGED <<labelEpoch, runs, green, autoEnabled, mergedSha, mergedBy>>

AddLabel(label) ==
    /\ mergedSha = 0
    /\ head > 0
    /\ labelEpoch[label] = 0
    /\ labelEpoch' = [labelEpoch EXCEPT ![label] = head]
    /\ UNCHANGED <<head, critical, enrolled, runs, green, autoEnabled, mergedSha, mergedBy>>

RemoveLabel(label) ==
    /\ mergedSha = 0
    /\ labelEpoch[label] # 0
    /\ labelEpoch' = [labelEpoch EXCEPT ![label] = 0]
    /\ (IF RetractOnUnlabel
        THEN green' = [green EXCEPT ![head] = [green[head] EXCEPT !.valid = FALSE]]
        ELSE UNCHANGED green)
    /\ UNCHANGED <<head, critical, enrolled, runs, autoEnabled, mergedSha, mergedBy>>

StartRun(r) ==
    /\ mergedSha = 0
    /\ head > 0
    /\ runs[r].state = "free"
    /\ runs' = [runs EXCEPT ![r] =
        [ state |-> "running", sha |-> head,
          snapOwner |-> labelEpoch["owner"] # 0,
          snapRule |-> labelEpoch["rule"] # 0,
          snapAuto |-> labelEpoch["auto"] # 0,
          reqOwner |-> FALSE, reqRule |-> FALSE, reqAuto |-> FALSE,
          valHead |-> 0, valOwner |-> 0, valRule |-> 0, valAuto |-> 0 ]]
    /\ UNCHANGED <<head, critical, enrolled, labelEpoch, green, autoEnabled, mergedSha, mergedBy>>

Rerun(r) ==
    /\ mergedSha = 0
    /\ runs[r].state = "done"
    /\ runs' = [runs EXCEPT ![r] =
        [ state |-> "running", sha |-> runs[r].sha,
          snapOwner |-> runs[r].snapOwner, snapRule |-> runs[r].snapRule, snapAuto |-> runs[r].snapAuto,
          reqOwner |-> FALSE, reqRule |-> FALSE, reqAuto |-> FALSE,
          valHead |-> 0, valOwner |-> 0, valRule |-> 0, valAuto |-> 0 ]]
    /\ UNCHANGED <<head, critical, enrolled, labelEpoch, green, autoEnabled, mergedSha, mergedBy>>

CancelRun(r) ==
    /\ mergedSha = 0
    /\ runs[r].state \in {"running", "validated"}
    /\ LET currentLabels == [l \in Labels |-> labelEpoch[l] # 0] IN
        \/ runs[r].sha # head
        \/ runs[r].snapOwner # currentLabels["owner"]
        \/ runs[r].snapRule # currentLabels["rule"]
        \/ runs[r].snapAuto # currentLabels["auto"]
    /\ runs' = [runs EXCEPT ![r] = [runs[r] EXCEPT !.state = "canceled"]]
    /\ UNCHANGED <<head, critical, enrolled, labelEpoch, green, autoEnabled, mergedSha, mergedBy>>

NeedsOwner(sha) == enrolled[sha]

NeedsRule(sha) ==
    critical[sha] /\ ~((~enrolled[sha]) /\ OwnerBypass)

NeedsAuto(r) == enrolled[runs[r].sha] /\ (AutoContract \/ runs[r].snapAuto)

SnapshotFresh(label, snapshotPresent, sha) ==
    snapshotPresent /\ Fresh(label, sha)

ValidationOK(r) ==
    LET sha == runs[r].sha IN
    /\ sha = head
    /\ (~NeedsOwner(sha) \/ SnapshotFresh("owner", runs[r].snapOwner, sha))
    /\ (~NeedsRule(sha) \/ SnapshotFresh("rule", runs[r].snapRule, sha))
    /\ (~NeedsAuto(r) \/ SnapshotFresh("auto", runs[r].snapAuto, sha))

ValidatePass(r) ==
    /\ mergedSha = 0
    /\ runs[r].state = "running"
    /\ ValidationOK(r)
    /\ LET sha == runs[r].sha IN
       runs' = [runs EXCEPT ![r] =
        [ state |-> "validated", sha |-> sha,
          snapOwner |-> runs[r].snapOwner, snapRule |-> runs[r].snapRule, snapAuto |-> runs[r].snapAuto,
          reqOwner |-> NeedsOwner(sha), reqRule |-> NeedsRule(sha), reqAuto |-> NeedsAuto(r),
          valHead |-> head,
          valOwner |-> IF NeedsOwner(sha) THEN labelEpoch["owner"] ELSE 0,
          valRule |-> IF NeedsRule(sha) THEN labelEpoch["rule"] ELSE 0,
          valAuto |-> IF NeedsAuto(r) THEN labelEpoch["auto"] ELSE 0 ]]
    /\ UNCHANGED <<head, critical, enrolled, labelEpoch, green, autoEnabled, mergedSha, mergedBy>>

PublishOK(r) ==
    LET sha == runs[r].sha IN
    /\ sha = head
    /\ (~runs[r].reqOwner \/ Fresh("owner", sha))
    /\ (~runs[r].reqRule \/ Fresh("rule", sha))
    /\ (~runs[r].reqAuto \/ Fresh("auto", sha))

ReportGreen(r) ==
    /\ mergedSha = 0
    /\ runs[r].state = "validated"
    /\ (PublishRecheck => PublishOK(r))
    /\ LET sha == runs[r].sha IN
        /\ green' = [green EXCEPT ![sha] =
            [ valid |-> TRUE, valHead |-> runs[r].valHead,
              reqOwner |-> runs[r].reqOwner, reqRule |-> runs[r].reqRule, reqAuto |-> runs[r].reqAuto,
              valOwner |-> runs[r].valOwner, valRule |-> runs[r].valRule, valAuto |-> runs[r].valAuto ]]
        /\ runs' = [runs EXCEPT ![r] = [runs[r] EXCEPT !.state = "done"]]
    /\ UNCHANGED <<head, critical, enrolled, labelEpoch, autoEnabled, mergedSha, mergedBy>>

EnableAutoMerge ==
    /\ mergedSha = 0
    /\ ~autoEnabled
    /\ autoEnabled' = TRUE
    /\ UNCHANGED <<head, critical, enrolled, labelEpoch, runs, green, mergedSha, mergedBy>>

MergeRecheck(p) ==
    /\ Fresh("owner", p)
    /\ (~critical[p] \/ Fresh("rule", p))
    /\ (~(AutoContract \/ autoEnabled) \/ Fresh("auto", p))

MergePre ==
    /\ mergedSha = 0
    /\ head > 0
    /\ (RequireGreen => green[head].valid)
    /\ (MergeTimeRecheck => MergeRecheck(head))

HumanMerge ==
    /\ MergePre
    /\ mergedSha' = head
    /\ mergedBy' = "human"
    /\ UNCHANGED <<head, critical, enrolled, labelEpoch, runs, green, autoEnabled>>

AutoMerge ==
    /\ MergePre
    /\ autoEnabled
    /\ mergedSha' = head
    /\ mergedBy' = "auto"
    /\ UNCHANGED <<head, critical, enrolled, labelEpoch, runs, green, autoEnabled>>

Next ==
    \/ Push
    \/ \E label \in Labels: AddLabel(label)
    \/ \E label \in Labels: RemoveLabel(label)
    \/ \E r \in RunIds: StartRun(r)
    \/ \E r \in RunIds: Rerun(r)
    \/ \E r \in RunIds: CancelRun(r)
    \/ \E r \in RunIds: ValidatePass(r)
    \/ \E r \in RunIds: ReportGreen(r)
    \/ EnableAutoMerge
    \/ HumanMerge
    \/ AutoMerge

Spec == Init /\ [][Next]_vars

(* Requested safety invariants. Label freshness is represented by equality with the merged push epoch. *)
NoMergeWithoutFreshOwnerApproval ==
    mergedSha = 0 \/ Fresh("owner", mergedSha)

EnrolledMergeHasFreshOwnerApproval ==
    mergedSha = 0 \/ (~enrolled[mergedSha] \/ Fresh("owner", mergedSha))

PushMakesLabelsStale ==
    mergedSha = 0 \/
    LET g == green[mergedSha] IN
    /\ (g.reqOwner => g.valOwner = mergedSha)
    /\ (g.reqRule => g.valRule = mergedSha)
    /\ (g.reqAuto => g.valAuto = mergedSha)

CriticalEditNeedsBoth ==
    mergedSha = 0 \/
    (~critical[mergedSha] \/ (Fresh("owner", mergedSha) /\ Fresh("rule", mergedSha)))

AutoMergeOnlyWithLabel ==
    mergedBy # "auto" \/ Fresh("auto", mergedSha)

GreenStatusMatchesHead ==
    mergedSha = 0 \/
    LET g == green[mergedSha] IN
    /\ g.valid
    /\ g.valHead = mergedSha
    /\ (g.reqOwner => labelEpoch["owner"] = g.valOwner)
    /\ (g.reqRule => labelEpoch["rule"] = g.valRule)
    /\ (g.reqAuto => labelEpoch["auto"] = g.valAuto)

=============================================================================
