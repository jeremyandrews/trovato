--------------------------- MODULE EdgeCacheDrain ---------------------------
(***************************************************************************)
(* How a write's edge cache tags reach the CDN: crates/kernel/src/         *)
(* edge_cache/mod.rs and docs/deployment/cdn.md.                           *)
(*                                                                         *)
(* A write commits and then adds the tags it changed to the process's      *)
(* pending set (`edge_cache::purge`). More than MaxPending distinct tags   *)
(* turn the set into "everything". A drain takes the whole pending set and *)
(* dispatches it to a purge plugin as one `tap_cache_purge` call. The      *)
(* background drain and an admin's manual purge can each be in the middle  *)
(* of a dispatch, so up to MaxInFlight dispatches overlap. A drain runs on *)
(* a task of its own, so a caller that stops waiting does not end it:      *)
(* every dispatch taken is answered.                                       *)
(*                                                                         *)
(* This is one plugin's view. With several purge plugins, the code keeps   *)
(* what a plugin failed for that plugin alone and sends new tags to every  *)
(* plugin, so each plugin's view is this model and a plugin that keeps     *)
(* failing changes nothing for the others.                                 *)
(*                                                                         *)
(* The plugin either accepts the purge (it is queued, and the plugin queue *)
(* retries delivery to the CDN from there) or fails (a trap, a CPU or wall *)
(* clock cutoff, or an `Err` from the tap, such as a failed queue push).   *)
(* With RetryOnFailure FALSE, the design before B405, a failed dispatch's *)
(* tags are logged by the dispatcher and dropped. With it TRUE they are    *)
(* kept for the plugin and sent again by the next drain, merged with what *)
(* is pending then.                                                        *)
(*                                                                         *)
(* A purge plugin is enabled throughout (with none, there is no CDN to     *)
(* purge). The pending set lives in the process: a crash loses it, as it   *)
(* loses the write's process; that is not modelled.                        *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Tags,           \* the tags writes touch
    MaxPending,     \* above this many pending tags a drain purges everything
    MaxWrites,      \* writes in one behaviour
    MaxFailures,    \* failed dispatches in one behaviour
    MaxInFlight,    \* dispatches that may overlap
    RetryOnFailure

ASSUME MaxPending \in Nat /\ MaxWrites \in Nat /\ MaxFailures \in Nat
ASSUME MaxInFlight \in Nat \ {0} /\ RetryOnFailure \in BOOLEAN

VARIABLES
    dirty,      \* tags written whose pages the CDN may still hold
    toAdd,      \* tags of committed writes not yet added to the pending set
    pending,    \* the pending set
    pendingAll, \* the pending set is "everything"
    inflight,   \* dispatches taken and not yet answered: [tags, all, after]
    writes, failures

vars == <<dirty, toAdd, pending, pendingAll, inflight, writes, failures>>

(* A dispatch: the tags it names, whether it purges everything, and which *)
(* tags were written again after it was taken (its purge may land before   *)
(* the CDN cached the newer page, so it does not discharge them).          *)
Dispatches == [tags : SUBSET Tags, all : BOOLEAN, after : SUBSET Tags]

TypeOK ==
    /\ dirty \subseteq Tags /\ toAdd \subseteq Tags /\ pending \subseteq Tags
    /\ pendingAll \in BOOLEAN
    /\ inflight \subseteq Dispatches
    /\ Cardinality(inflight) <= MaxInFlight

Init ==
    /\ dirty = {} /\ toAdd = {} /\ pending = {} /\ pendingAll = FALSE
    /\ inflight = {} /\ writes = 0 /\ failures = 0

(* `pending` plus `ts`, as `edge_cache::purge` records it. *)
AddTo(ts, all) ==
    IF pendingAll \/ all \/ Cardinality(pending \cup ts) > MaxPending
      THEN /\ pending' = {} /\ pendingAll' = TRUE
      ELSE /\ pending' = pending \cup ts /\ pendingAll' = FALSE

(* A write of tag t commits. *)
Commit(t) ==
    /\ writes < MaxWrites
    /\ writes' = writes + 1
    /\ dirty' = dirty \cup {t}
    /\ toAdd' = toAdd \cup {t}
    /\ inflight' = {[d EXCEPT !.after = @ \cup {t}] : d \in inflight}
    /\ UNCHANGED <<pending, pendingAll, failures>>

(* Right after the commit, the write records its tag. *)
Add(t) ==
    /\ t \in toAdd
    /\ toAdd' = toAdd \ {t}
    /\ AddTo({t}, FALSE)
    /\ UNCHANGED <<dirty, inflight, writes, failures>>

(* A drain takes the whole pending set and starts one dispatch. *)
Take ==
    /\ pending # {} \/ pendingAll
    /\ Cardinality(inflight) < MaxInFlight
    /\ inflight' = inflight \cup
                   {[tags |-> pending, all |-> pendingAll, after |-> {}]}
    /\ pending' = {} /\ pendingAll' = FALSE
    /\ UNCHANGED <<dirty, toAdd, writes, failures>>

Covered(d) == IF d.all THEN Tags ELSE d.tags

(* The plugin accepts the purge: the CDN drops what it names, except what *)
(* was written again after the dispatch was taken.                        *)
Accept(d) ==
    /\ d \in inflight
    /\ inflight' = inflight \ {d}
    /\ dirty' = dirty \ (Covered(d) \ d.after)
    /\ UNCHANGED <<toAdd, pending, pendingAll, writes, failures>>

(* The plugin fails. *)
Fail(d) ==
    /\ d \in inflight
    /\ failures < MaxFailures
    /\ failures' = failures + 1
    /\ inflight' = inflight \ {d}
    /\ IF RetryOnFailure
         THEN AddTo(d.tags, d.all)
         ELSE UNCHANGED <<pending, pendingAll>>
    /\ UNCHANGED <<dirty, toAdd, writes>>

Next ==
    \/ \E t \in Tags : Commit(t) \/ Add(t)
    \/ Take
    \/ \E d \in inflight : Accept(d) \/ Fail(d)

(* The background task drains once a second, and every dispatch is        *)
(* answered. Failures are bounded by MaxFailures, so a dispatch is         *)
(* eventually accepted.                                                    *)
Fairness ==
    /\ \A t \in Tags : WF_vars(Add(t))
    /\ WF_vars(Take)
    /\ \A d \in Dispatches : WF_vars(Accept(d) \/ Fail(d))

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
(* Properties. *)

(* A written tag the CDN may still hold is always on its way: waiting to   *)
(* be added, pending, or in a dispatch that has not been answered. Never   *)
(* dropped.                                                                *)
NeverDropped ==
    \A t \in dirty :
        \/ t \in toAdd
        \/ t \in pending \/ pendingAll
        \/ \E d \in inflight : t \in Covered(d) \ d.after

(* Every written tag is purged at least once after its write. *)
EventuallyPurged == \A t \in Tags : t \in dirty ~> t \notin dirty

=============================================================================
