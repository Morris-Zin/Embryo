---- MODULE SqlReadTemplate ----
EXTENDS Naturals

CONSTANTS ReusePriorBindings, IgnoreRootCheck
VARIABLES template, db, request, observed, root
vars == <<template, db, request, observed, root>>

Shapes == {"single", "compound"}
Bindings == {0, 1}
Native(shape, binding, version) ==
    CASE shape = "single" -> <<binding, version>>
      [] OTHER -> <<version, binding>>

Init ==
    /\ template = [valid |-> FALSE, shape |-> "single", first |-> 0]
    /\ db = 0 /\ root = TRUE
    /\ request = [active |-> FALSE, view |-> 0, allowed |-> FALSE]
    /\ observed = [native |-> "none", actual |-> "none"]

Begin(allowed) ==
    /\ ~request.active
    /\ request' = [active |-> TRUE, view |-> db, allowed |-> allowed]
    /\ UNCHANGED <<template, db, observed, root>>

ConcurrentWrite ==
    /\ db < 2
    /\ db' = db + 1
    /\ UNCHANGED <<template, request, observed, root>>

ChangeSchema ==
    /\ root' = ~root
    /\ UNCHANGED <<template, db, request, observed>>

LocalWrite ==
    /\ request.active /\ request.allowed /\ request.view < 3
    /\ request' = [request EXCEPT !.view = @ + 1]
    /\ UNCHANGED <<template, db, observed, root>>

Read(shape, binding, eligible) ==
    /\ request.active
    /\ LET use == request.allowed /\ eligible /\ (root \/ IgnoreRootCheck)
           hit == use /\ template.valid /\ template.shape = shape
           picked == IF hit /\ ReusePriorBindings THEN template.first ELSE binding
           native == IF request.allowed
                     THEN <<root, Native(shape, binding, request.view)>>
                     ELSE "denied"
           actual == IF use THEN <<TRUE, Native(shape, picked, request.view)>> ELSE native
       IN /\ observed' = [native |-> native, actual |-> actual]
          /\ template' = IF use /\ ~hit
                        THEN [valid |-> TRUE, shape |-> shape, first |-> binding]
                        ELSE template
    /\ UNCHANGED <<db, request, root>>

End ==
    /\ request.active
    /\ request' = [request EXCEPT !.active = FALSE]
    /\ template' = [template EXCEPT !.valid = FALSE]
    /\ UNCHANGED <<db, observed, root>>

Next ==
    \/ Begin(TRUE) \/ Begin(FALSE) \/ ConcurrentWrite \/ LocalWrite \/ End \/ ChangeSchema
    \/ \E shape \in Shapes, binding \in Bindings, eligible \in BOOLEAN :
        Read(shape, binding, eligible)

Spec == Init /\ [][Next]_vars
ReadsMatchNative == observed.actual = observed.native
====
