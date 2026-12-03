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
(* A cache entry is dropped once it has lived TTL ticks.                   *)
(*                                                                         *)
(* Redis can, between any two steps:                                       *)
(*   go unreachable and come back with its data (a network outage);       *)
(*   restart empty (no persistence), with a new run id;                    *)
(*   fail over to a replica lagging up to MaxLag writes behind the         *)
(*     primary, with a new run id (the replica is another process);        *)
(*   lose the hash while staying up (FLUSHDB, eviction, a DEL).            *)
(* A bump the primary acknowledged and the replica had not received is     *)
(* lost by the failover: the model keeps the primary's last MaxLag hash    *)
(* states and fails over to any of them.                                   *)
(*                                                                         *)
(* Three switches select the design:                                       *)
(*   UseEpoch:  the hash carries an `_epoch` field, a random value a       *)
(*              poller writes with HSETNX when it is missing; a different  *)
(*              epoch than the one last seen clears every kind.            *)
(*   UseRunId:  each poll also reads Redis's run_id (INFO server); a       *)
(*              different run id clears every kind.                        *)
(*   UseOwed:   a bump that fails is remembered by the writing server,    *)
(*              which sends it with its next successful poll.             *)
(* All three FALSE is the design before B405. All three TRUE is the       *)
(* design after it.                                                        *)
(*                                                                         *)
(* Loads are atomic: a load reads the committed value and stores it in one *)
(* step. Failover is atomic: once it happens no server talks to the old    *)
(* primary (no split brain).                                               *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets, TLC

CONSTANTS
    Servers,        \* the application servers
    Kinds,          \* the cache kinds
    MaxLag,         \* how many hash states a replica can lag behind
    TTL,            \* ticks a cache entry lives at most
    MaxWrites,      \* writes in one behaviour (keeps the model finite)
    MaxFaults,      \* Redis restarts, failovers, flushes and outages
    UseEpoch, UseRunId, UseOwed

ASSUME MaxLag \in Nat /\ TTL \in Nat \ {0} /\ MaxWrites \in Nat
ASSUME MaxFaults \in Nat
ASSUME {UseEpoch, UseRunId, UseOwed} \subseteq BOOLEAN

None == 0          \* no value cached; versions start at 1
NoEpoch == 0       \* the hash has no `_epoch` field
Cap == 3           \* the elapsed tick counters stop here

(* A hash: its epoch field and one counter per kind (0: field absent). *)
EmptyHash == [ep |-> NoEpoch, ctr |-> [k \in Kinds |-> 0]]

VARIABLES
    db,         \* db[k]: the latest committed version of kind k
    cache,      \* cache[s][k]: the version server s serves, or None
    age,        \* age[s][k]: ticks that entry has lived
    up,         \* Redis is reachable
    inst,       \* Redis's run id
    hash,       \* the `cache:gen` hash
    hist,       \* the primary's previous hash states, newest last
    nextId,     \* a fresh run id or epoch value
    seen,       \* seen[s]: run id and hash at s's last successful poll
    owed,       \* owed[s]: kinds s failed to bump and still owes
    inflight,   \* bumps spawned and not yet sent, as <<server, kind>>
    polled,     \* polled[s]: s has polled since the last tick
    sinceWrite, \* sinceWrite[k]: ticks since kind k's last write
    sinceReach, \* ticks Redis has been reachable without a break
    writes, faults

vars == <<db, cache, age, up, inst, hash, hist, nextId, seen, owed,
          inflight, polled, sinceWrite, sinceReach, writes, faults>>

Min(a, b) == IF a < b THEN a ELSE b

TypeOK ==
    /\ db \in [Kinds -> 1..MaxWrites + 1]
    /\ cache \in [Servers -> [Kinds -> 0..MaxWrites + 1]]
    /\ age \in [Servers -> [Kinds -> 0..TTL]]
    /\ up \in BOOLEAN
    /\ inflight \subseteq Servers \X Kinds
    /\ owed \in [Servers -> SUBSET Kinds]
    /\ polled \in [Servers -> BOOLEAN]
    /\ sinceWrite \in [Kinds -> 0..Cap]
    /\ sinceReach \in 0..Cap

Init ==
    /\ db = [k \in Kinds |-> 1]
    /\ cache = [s \in Servers |-> [k \in Kinds |-> None]]
    /\ age = [s \in Servers |-> [k \in Kinds |-> 0]]
    /\ up = TRUE
    /\ inst = 1
    /\ hash = EmptyHash
    /\ hist = <<>>
    /\ nextId = 2
    /\ seen = [s \in Servers |-> [inst |-> 1, h |-> EmptyHash]]
    /\ owed = [s \in Servers |-> {}]
    /\ inflight = {}
    /\ polled = [s \in Servers |-> FALSE]
    /\ sinceWrite = [k \in Kinds |-> Cap]
    /\ sinceReach = Cap
    /\ writes = 0
    /\ faults = 0

(* The primary's hash becomes h; the state it leaves joins the history a  *)
(* replica may still be at.                                               *)
Remember(old) ==
    IF MaxLag = 0 THEN <<>>
    ELSE IF Len(hist) < MaxLag THEN Append(hist, old)
    ELSE Append(Tail(hist), old)

Bumped(h, ks) ==
    [h EXCEPT !.ctr = [k \in Kinds |-> IF k \in ks THEN @[k] + 1 ELSE @[k]]]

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
    /\ sinceWrite' = [sinceWrite EXCEPT ![k] = 0]
    /\ UNCHANGED <<age, up, inst, hash, hist, nextId, seen, owed, polled,
                   sinceReach, faults>>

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
    /\ UNCHANGED <<db, cache, age, up, inst, nextId, seen, polled,
                   sinceWrite, sinceReach, writes, faults>>

(* Server s loads kind k from Postgres into its cache. *)
Load(s, k) ==
    /\ cache[s][k] = None
    /\ cache' = [cache EXCEPT ![s][k] = db[k]]
    /\ age' = [age EXCEPT ![s][k] = 0]
    /\ UNCHANGED <<db, up, inst, hash, hist, nextId, seen, owed, inflight,
                   polled, sinceWrite, sinceReach, writes, faults>>

(* One poll by server s. Unreachable: nothing changes but the attempt.    *)
(* Reachable: send what s owes, set the epoch if it is missing, read the  *)
(* run id and the hash in one go, and clear what changed.                 *)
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
               all == \/ (UseEpoch /\ h2.ep # old.h.ep)
                      \/ (UseRunId /\ inst # old.inst)
               cleared == {k \in Kinds :
                             all \/ h2.ctr[k] # old.h.ctr[k]}
           IN /\ hash' = h2
              /\ hist' = IF owed[s] # {} THEN Remember(hash) ELSE hist
              /\ nextId' = IF setEpoch THEN nextId + 1 ELSE nextId
              /\ owed' = [owed EXCEPT ![s] = {}]
              /\ seen' = [seen EXCEPT ![s] = [inst |-> inst, h |-> h2]]
              /\ cache' = [cache EXCEPT ![s] =
                             [k \in Kinds |-> IF k \in cleared THEN None
                                              ELSE @[k]]]
    /\ UNCHANGED <<db, age, up, inst, inflight, sinceWrite, sinceReach,
                   writes, faults>>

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
    /\ sinceWrite' = [k \in Kinds |-> Min(sinceWrite[k] + 1, Cap)]
    /\ sinceReach' = IF up THEN Min(sinceReach + 1, Cap) ELSE 0
    /\ UNCHANGED <<db, up, inst, hash, hist, nextId, seen, owed, inflight,
                   writes, faults>>

-----------------------------------------------------------------------------
(* Redis faults. *)

Fault == faults < MaxFaults /\ faults' = faults + 1

(* The network to Redis breaks; Redis itself keeps its data. *)
GoDown ==
    /\ up /\ Fault
    /\ up' = FALSE
    /\ sinceReach' = 0
    /\ UNCHANGED <<db, cache, age, inst, hash, hist, nextId, seen, owed,
                   inflight, polled, sinceWrite, writes>>

ComeBack ==
    /\ ~up
    /\ up' = TRUE
    /\ UNCHANGED <<db, cache, age, inst, hash, hist, nextId, seen, owed,
                   inflight, polled, sinceWrite, sinceReach, writes, faults>>

(* Redis restarts without persistence: a new process, an empty hash. *)
RestartEmpty ==
    /\ Fault
    /\ up' = TRUE
    /\ inst' = nextId
    /\ nextId' = nextId + 1
    /\ hash' = EmptyHash
    /\ hist' = <<>>
    /\ sinceReach' = 0
    /\ UNCHANGED <<db, cache, age, seen, owed, inflight, polled, sinceWrite,
                   writes>>

(* A replica that had received all but the last `lag` hash changes is     *)
(* promoted.                                                               *)
Failover(lag) ==
    /\ Fault
    /\ lag <= Len(hist)
    /\ up' = TRUE
    /\ inst' = nextId
    /\ nextId' = nextId + 1
    /\ hash' = IF lag = 0 THEN hash ELSE hist[Len(hist) - lag + 1]
    /\ hist' = <<>>
    /\ sinceReach' = 0
    /\ UNCHANGED <<db, cache, age, seen, owed, inflight, polled, sinceWrite,
                   writes>>

(* The hash is lost while Redis stays up: FLUSHDB, eviction, a DEL. *)
Flush ==
    /\ up /\ Fault
    /\ hash' = EmptyHash
    /\ hist' = Remember(hash)
    /\ UNCHANGED <<db, cache, age, up, inst, nextId, seen, owed, inflight,
                   polled, sinceWrite, sinceReach, writes>>

-----------------------------------------------------------------------------

Next ==
    \/ \E s \in Servers, k \in Kinds : Write(s, k) \/ SendBump(s, k) \/ Load(s, k)
    \/ \E s \in Servers : Poll(s)
    \/ Tick
    \/ GoDown \/ ComeBack \/ RestartEmpty \/ Flush
    \/ \E lag \in 0..MaxLag : Failover(lag)

Spec == Init /\ [][Next]_vars

(* The servers are interchangeable: TLC checks one of each mirror pair. *)
ServerSymmetry == Permutations(Servers)

-----------------------------------------------------------------------------
(* Properties. *)

Stale(s, k) == cache[s][k] # None /\ cache[s][k] < db[k]

(* The guarantee. A server serves an older value than the latest committed *)
(* write of its kind only while one of these holds:                        *)
(*   fewer than two ticks have passed since that write: the server has not *)
(*     yet made the poll that follows the write's bump;                    *)
(*   fewer than three ticks have passed since Redis last became reachable *)
(*     (came back, restarted or failed over): the writer has not yet sent  *)
(*     the bump it owes, or the server has not yet polled after that;     *)
(*   neither, while Redis stays unreachable, but then the entry is younger *)
(*     than its TTL (TTLBound).                                            *)
(* sinceReach stays 0 while Redis is unreachable, so the second clause     *)
(* covers every outage, and TTLBound alone bounds staleness during one.    *)
BoundedStaleness ==
    \A s \in Servers, k \in Kinds :
        Stale(s, k) => (sinceWrite[k] < 2 \/ sinceReach < 3)

(* No entry, stale or not, outlives its TTL. *)
TTLBound ==
    \A s \in Servers, k \in Kinds : cache[s][k] # None => age[s][k] < TTL

=============================================================================
