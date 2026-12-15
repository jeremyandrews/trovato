-------------------------- MODULE CacheGenerations --------------------------
(***************************************************************************)
(* How a write on one Trovato server makes every other server drop its     *)
(* in-process copy of what changed: crates/kernel/src/cache/generation.rs. *)
(*                                                                         *)
(* A write commits to Postgres, clears its own server's cache of that      *)
(* kind, and bumps the kind's counter in the Redis hash `cache:gen`. Every *)
(* server polls the hash once a poll interval and clears a kind whose      *)
(* counter differs from what it saw last.                                  *)
(*                                                                         *)
(* Time is counted in ticks of one poll interval. Every server polls       *)
(* exactly once between two ticks (a poll is attempted whether or not      *)
(* Redis answers), and a bump a write spawned runs before the next tick.   *)
(* Redis either answers within the tick or counts as unreachable for it:   *)
(* a command that hangs until its timeout is an outage, and the bound      *)
(* after an outage runs from when Redis answers again. A cache entry is    *)
(* dropped once it has lived TTL ticks.                                    *)
(*                                                                         *)
(* Servers start with no baseline: they may fill their caches before their *)
(* first successful poll (Redis unreachable at startup). The code reads a  *)
(* baseline before it fills any cache when it can; this is the case where  *)
(* it could not.                                                           *)
(*                                                                         *)
(* Redis can, between any two steps:                                       *)
(*   go unreachable and come back with its data (a network outage);       *)
(*   restart empty (no persistence), as a new process;                     *)
(*   restart from a snapshot up to MaxLag hash changes old, as a new       *)
(*     process that keeps its replication id and the epoch;                *)
(*   fail over to a replica lagging up to MaxLag hash changes, a new       *)
(*     process with a new replication id;                                  *)
(*   fail back to the process that was primary before the last failover,   *)
(*     which keeps its run id and gets a new replication id;               *)
(*   lose the hash while staying up (FLUSHDB, eviction, a DEL).            *)
(* A bump the primary acknowledged and the replica had not received is     *)
(* lost by the failover: the model keeps the primary's last MaxLag hash    *)
(* states and promotes any of them.                                        *)
(*                                                                         *)
(* A cell of Kinds is a kind's cache for one site. A write that belongs to *)
(* one site (the cells in Scoped) is bumped by appending the cell to the   *)
(* stream `cache:gen:scoped`, not by a counter; a poll clears a scoped     *)
(* cell when the stream, read from the length this server last saw, names  *)
(* it. The stream is part of the hash's state here: every loss, lag and    *)
(* reset of the hash is the stream's, and the epoch, run id and            *)
(* replication id checks cover both. The code also clears every kind when *)
(* a server's two successful reads are further apart than the stream is    *)
(* kept; the model keeps the stream whole, which that only narrows.        *)
(*                                                                         *)
(* Switches select the design:                                             *)
(*   UseEpoch:      the hash carries an `_epoch` field, a random value a   *)
(*                  poll writes with HSETNX when it is missing; a          *)
(*                  different epoch than last seen clears every kind.      *)
(*   UseRunId:      each poll also reads Redis's run_id (INFO server); a   *)
(*                  different one clears every kind.                       *)
(*   UseReplId:     each poll also reads master_replid (INFO replication), *)
(*                  new on every promotion; a different one clears every   *)
(*                  kind.                                                  *)
(*   UseOwed:       a bump that fails is remembered by the writing         *)
(*                  server, which sends it with its next successful poll.  *)
(*   UseFirstClear: a poll with no earlier read to compare with clears     *)
(*                  every kind, rather than only recording what it read.   *)
(* All FALSE is the design before B405. All TRUE is the design after it.   *)
(*                                                                         *)
(* Loads are atomic: a load reads the committed value and stores it in one *)
(* step. Clears take effect: a clear whose reload from Postgres fails is   *)
(* tried again by the code on every poll, and is not modelled. Failover is *)
(* atomic: once it happens no server talks to the old primary (no split    *)
(* brain).                                                                 *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets, TLC

CONSTANTS
    Servers,        \* the application servers
    Kinds,          \* the cache cells: a kind's cache, one site's
    Scoped,         \* the cells whose bumps go through the stream
    MaxLag,         \* how many hash states a replica can lag behind
    TTL,            \* ticks a cache entry lives at most
    MaxWrites,      \* writes in one behaviour (keeps the model finite)
    MaxFaults,      \* Redis restarts, failovers, flushes and outages
    UseEpoch, UseRunId, UseReplId, UseOwed, UseFirstClear

ASSUME MaxLag \in Nat /\ TTL \in Nat \ {0} /\ MaxWrites \in Nat
ASSUME MaxFaults \in Nat
ASSUME Scoped \subseteq Kinds
ASSUME {UseEpoch, UseRunId, UseReplId, UseOwed, UseFirstClear} \subseteq BOOLEAN

None == 0          \* no value cached; versions start at 1
NoEpoch == 0       \* the hash has no `_epoch` field
NoRun == 0         \* no earlier primary to fail back to
Cap == 3           \* sinceReach stops here
VCap == 2          \* vAge stops here: only "under two ticks" matters
Versions == 1..MaxWrites + 1

(* A hash: its epoch field and one counter per kind (0: field absent). *)
EmptyHash == [ep |-> NoEpoch, ctr |-> [k \in Kinds |-> 0], log |-> <<>>]

(* What a server has not read yet. *)
Unread == [valid |-> FALSE, run |-> NoRun, repl |-> 0, h |-> EmptyHash]

VARIABLES
    db,         \* db[k]: the latest committed version of kind k
    cache,      \* cache[s][k]: the version server s serves, or None
    age,        \* age[s][k]: ticks that entry has lived
    up,         \* Redis is reachable
    run,        \* the primary's run id
    repl,       \* the primary's replication id
    prevRun,    \* the run id of the primary before the last failover
    hash,       \* the `cache:gen` hash
    hist,       \* the primary's previous hash states, newest last
    nextId,     \* a fresh run id, replication id or epoch value
    seen,       \* seen[s]: what s read at its last successful poll
    owed,       \* owed[s]: kinds s failed to bump and still owes
    inflight,   \* bumps spawned and not yet sent, as <<server, kind>>
    polled,     \* polled[s]: s has polled since the last tick
    vAge,       \* vAge[k][v]: ticks since version v of kind k committed
    sinceReach, \* ticks Redis has been reachable without a break
    writes, faults

vars == <<db, cache, age, up, run, repl, prevRun, hash, hist, nextId, seen,
          owed, inflight, polled, vAge, sinceReach, writes, faults>>

Min(a, b) == IF a < b THEN a ELSE b

TypeOK ==
    /\ db \in [Kinds -> Versions]
    /\ cache \in [Servers -> [Kinds -> 0..MaxWrites + 1]]
    /\ age \in [Servers -> [Kinds -> 0..TTL]]
    /\ up \in BOOLEAN
    /\ inflight \subseteq Servers \X Kinds
    /\ owed \in [Servers -> SUBSET Kinds]
    /\ polled \in [Servers -> BOOLEAN]
    /\ vAge \in [Kinds -> [Versions -> 0..VCap]]
    /\ sinceReach \in 0..Cap

Init ==
    /\ db = [k \in Kinds |-> 1]
    /\ cache = [s \in Servers |-> [k \in Kinds |-> None]]
    /\ age = [s \in Servers |-> [k \in Kinds |-> 0]]
    /\ up = TRUE
    /\ run = 1
    /\ repl = 2
    /\ prevRun = NoRun
    /\ hash = EmptyHash
    /\ hist = <<>>
    /\ nextId = 3
    /\ seen = [s \in Servers |-> Unread]
    /\ owed = [s \in Servers |-> {}]
    /\ inflight = {}
    /\ polled = [s \in Servers |-> FALSE]
    /\ vAge = [k \in Kinds |-> [v \in Versions |-> VCap]]
    /\ sinceReach = Cap
    /\ writes = 0
    /\ faults = 0

(* The primary's hash changes; the state it leaves joins the history a    *)
(* replica or a snapshot may still be at.                                  *)
Remember(old) ==
    IF MaxLag = 0 THEN <<>>
    ELSE IF Len(hist) < MaxLag THEN Append(hist, old)
    ELSE Append(Tail(hist), old)

(* The hash `lag` changes back, 0 being the current one. *)
Lagged(lag) == IF lag = 0 THEN hash ELSE hist[Len(hist) - lag + 1]

RECURSIVE SetToSeq(_)
SetToSeq(S) ==
    IF S = {} THEN <<>>
    ELSE LET x == CHOOSE x \in S : TRUE IN <<x>> \o SetToSeq(S \ {x})

(* A counter for each cell outside Scoped, a stream entry for each in it. *)
Bumped(h, ks) ==
    [h EXCEPT !.ctr = [k \in Kinds |->
                         IF k \in ks /\ k \notin Scoped THEN @[k] + 1 ELSE @[k]],
              !.log = @ \o SetToSeq(ks \cap Scoped)]

-----------------------------------------------------------------------------
(* Application steps. *)

(* Server s commits a write of kind k, clears its own copy, and spawns the *)
(* bump.                                                                   *)
Write(s, k) ==
    /\ writes < MaxWrites
    /\ writes' = writes + 1
    /\ db' = [db EXCEPT ![k] = @ + 1]
    /\ cache' = [cache EXCEPT ![s][k] = None]
    /\ inflight' = inflight \cup {<<s, k>>}
    /\ vAge' = [vAge EXCEPT ![k][db[k] + 1] = 0]
    /\ UNCHANGED <<age, up, run, repl, prevRun, hash, hist, nextId, seen,
                   owed, polled, sinceReach, faults>>

(* The spawned bump runs: HINCRBY, or a failure that is logged and, with  *)
(* UseOwed, remembered.                                                    *)
SendBump(s, k) ==
    /\ <<s, k>> \in inflight
    /\ inflight' = inflight \ {<<s, k>>}
    /\ IF up
         THEN /\ hash' = Bumped(hash, {k})
              /\ hist' = Remember(hash)
              /\ UNCHANGED owed
         ELSE /\ owed' = IF UseOwed
                           THEN [owed EXCEPT ![s] = @ \cup {k}]
                           ELSE owed
              /\ UNCHANGED <<hash, hist>>
    /\ UNCHANGED <<db, cache, age, up, run, repl, prevRun, nextId, seen,
                   polled, vAge, sinceReach, writes, faults>>

(* Server s loads kind k from Postgres into its cache. *)
Load(s, k) ==
    /\ cache[s][k] = None
    /\ cache' = [cache EXCEPT ![s][k] = db[k]]
    /\ age' = [age EXCEPT ![s][k] = 0]
    /\ UNCHANGED <<db, up, run, repl, prevRun, hash, hist, nextId, seen, owed,
                   inflight, polled, vAge, sinceReach, writes, faults>>

(* One poll by server s. Unreachable: nothing changes but the attempt.    *)
(* Reachable, in one transaction: send what s owes, set the epoch if it   *)
(* is missing, read the run id, the replication id and the hash, and      *)
(* clear what changed.                                                     *)
Poll(s) ==
    /\ ~polled[s]
    /\ polled' = [polled EXCEPT ![s] = TRUE]
    /\ IF ~up
         THEN UNCHANGED <<cache, hash, hist, nextId, seen, owed>>
         ELSE
           LET h1 == IF owed[s] # {} THEN Bumped(hash, owed[s]) ELSE hash
               setEpoch == UseEpoch /\ h1.ep = NoEpoch
               h2 == IF setEpoch THEN [h1 EXCEPT !.ep = nextId] ELSE h1
               old == seen[s]
               all == IF ~old.valid
                        THEN UseFirstClear
                        ELSE \/ (UseEpoch /\ h2.ep # old.h.ep)
                             \/ (UseRunId /\ run # old.run)
                             \/ (UseReplId /\ repl # old.repl)
               cleared == {k \in Kinds :
                             \/ all
                             \/ old.valid /\ k \notin Scoped
                                          /\ h2.ctr[k] # old.h.ctr[k]
                             \/ old.valid /\ k \in Scoped
                                          /\ \E i \in (Len(old.h.log) + 1)..Len(h2.log) :
                                               h2.log[i] = k}
           IN /\ hash' = h2
              /\ hist' = IF owed[s] # {} THEN Remember(hash) ELSE hist
              /\ nextId' = IF setEpoch THEN nextId + 1 ELSE nextId
              /\ owed' = [owed EXCEPT ![s] = {}]
              /\ seen' = [seen EXCEPT ![s] =
                            [valid |-> TRUE, run |-> run, repl |-> repl,
                             h |-> h2]]
              /\ cache' = [cache EXCEPT ![s] =
                             [k \in Kinds |-> IF k \in cleared THEN None
                                              ELSE @[k]]]
    /\ UNCHANGED <<db, age, up, run, repl, prevRun, inflight, vAge,
                   sinceReach, writes, faults>>

(* One poll interval passes. Every server has polled and every spawned    *)
(* bump has run; entries that reach their TTL are dropped.                *)
Tick ==
    /\ \A s \in Servers : polled[s]
    /\ inflight = {}
    /\ polled' = [s \in Servers |-> FALSE]
    /\ age' = [s \in Servers |-> [k \in Kinds |->
                 IF cache[s][k] = None THEN 0 ELSE Min(age[s][k] + 1, TTL)]]
    /\ cache' = [s \in Servers |-> [k \in Kinds |->
                   IF cache[s][k] # None /\ age[s][k] + 1 >= TTL
                     THEN None ELSE cache[s][k]]]
    /\ vAge' = [k \in Kinds |-> [v \in Versions |-> Min(vAge[k][v] + 1, VCap)]]
    /\ sinceReach' = IF up THEN Min(sinceReach + 1, Cap) ELSE 0
    /\ UNCHANGED <<db, up, run, repl, prevRun, hash, hist, nextId, seen, owed,
                   inflight, writes, faults>>

-----------------------------------------------------------------------------
(* Redis faults. *)

Fault == faults < MaxFaults /\ faults' = faults + 1

(* The network to Redis breaks; Redis itself keeps its data. *)
GoDown ==
    /\ up /\ Fault
    /\ up' = FALSE
    /\ sinceReach' = 0
    /\ UNCHANGED <<db, cache, age, run, repl, prevRun, hash, hist, nextId,
                   seen, owed, inflight, polled, vAge, writes>>

ComeBack ==
    /\ ~up
    /\ up' = TRUE
    /\ UNCHANGED <<db, cache, age, run, repl, prevRun, hash, hist, nextId,
                   seen, owed, inflight, polled, vAge, sinceReach, writes,
                   faults>>

(* Redis restarts without persistence: a new process, an empty hash. The *)
(* replication id is kept, the worst case.                                *)
RestartEmpty ==
    /\ Fault
    /\ up' = TRUE
    /\ run' = nextId
    /\ nextId' = nextId + 1
    /\ hash' = EmptyHash
    /\ hist' = <<>>
    /\ sinceReach' = 0
    /\ UNCHANGED <<db, cache, age, repl, prevRun, seen, owed, inflight,
                   polled, vAge, writes>>

(* Redis restarts from a snapshot taken `lag` hash changes ago: a new     *)
(* process that restores the replication id and the epoch with the data.  *)
RestartFromSnapshot(lag) ==
    /\ Fault
    /\ lag <= Len(hist)
    /\ up' = TRUE
    /\ run' = nextId
    /\ nextId' = nextId + 1
    /\ hash' = Lagged(lag)
    /\ hist' = <<>>
    /\ sinceReach' = 0
    /\ UNCHANGED <<db, cache, age, repl, prevRun, seen, owed, inflight,
                   polled, vAge, writes>>

(* A replica that had received all but the last `lag` hash changes, a     *)
(* process of its own, is promoted.                                        *)
Failover(lag) ==
    /\ Fault
    /\ lag <= Len(hist)
    /\ up' = TRUE
    /\ run' = nextId
    /\ repl' = nextId + 1
    /\ nextId' = nextId + 2
    /\ prevRun' = run
    /\ hash' = Lagged(lag)
    /\ hist' = <<>>
    /\ sinceReach' = 0
    /\ UNCHANGED <<db, cache, age, seen, owed, inflight, polled, vAge,
                   writes>>

(* The primary before the last failover, now a replica that had received *)
(* all but the last `lag` hash changes, is promoted again: same process,  *)
(* same run id, new replication id.                                        *)
Failback(lag) ==
    /\ Fault
    /\ prevRun # NoRun
    /\ lag <= Len(hist)
    /\ up' = TRUE
    /\ run' = prevRun
    /\ repl' = nextId
    /\ nextId' = nextId + 1
    /\ prevRun' = run
    /\ hash' = Lagged(lag)
    /\ hist' = <<>>
    /\ sinceReach' = 0
    /\ UNCHANGED <<db, cache, age, seen, owed, inflight, polled, vAge,
                   writes>>

(* The hash is lost while Redis stays up: FLUSHDB, eviction, a DEL. *)
Flush ==
    /\ up /\ Fault
    /\ hash' = EmptyHash
    /\ hist' = Remember(hash)
    /\ UNCHANGED <<db, cache, age, up, run, repl, prevRun, nextId, seen, owed,
                   inflight, polled, vAge, sinceReach, writes>>

-----------------------------------------------------------------------------

Next ==
    \/ \E s \in Servers, k \in Kinds : Write(s, k) \/ SendBump(s, k) \/ Load(s, k)
    \/ \E s \in Servers : Poll(s)
    \/ Tick
    \/ GoDown \/ ComeBack \/ RestartEmpty \/ Flush
    \/ \E lag \in 0..MaxLag :
         RestartFromSnapshot(lag) \/ Failover(lag) \/ Failback(lag)

Spec == Init /\ [][Next]_vars

(* The servers are interchangeable: TLC checks one of each mirror pair. *)
ServerSymmetry == Permutations(Servers)

-----------------------------------------------------------------------------
(* Properties. *)

Stale(s, k) == cache[s][k] # None /\ cache[s][k] < db[k]

(* Ticks since the write that made what s holds of k stale: the commit of  *)
(* the version after it. A later write does not restart this clock.        *)
StaleFor(s, k) == vAge[k][cache[s][k] + 1]

(* The guarantee. A server serves an older value than the latest committed *)
(* write of its kind only while one of these holds:                        *)
(*   fewer than two ticks have passed since the write that made it stale:  *)
(*     the server has not yet made the poll that follows that write's      *)
(*     bump;                                                               *)
(*   fewer than three ticks have passed since Redis last became reachable *)
(*     (came back, restarted or failed over): the writer has not yet sent  *)
(*     the bump it owes, or the server has not yet polled after that;     *)
(*   neither, while Redis stays unreachable, but then the entry is younger *)
(*     than its TTL (TTLBound).                                            *)
(* sinceReach stays 0 while Redis is unreachable, so the second clause     *)
(* covers every outage, and TTLBound alone bounds staleness during one.    *)
BoundedStaleness ==
    \A s \in Servers, k \in Kinds :
        Stale(s, k) => (StaleFor(s, k) < 2 \/ sinceReach < 3)

(* No entry, stale or not, outlives its TTL. *)
TTLBound ==
    \A s \in Servers, k \in Kinds : cache[s][k] # None => age[s][k] < TTL

=============================================================================
