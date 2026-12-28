import Trovato.PageCache

/-!
# What the page cache guarantees

The seven properties of the anonymous page cache (B400s), over the model in
`Trovato/PageCache.lean`, for every request, response and run: any list of
lookups, stores, commits, invalidations and expiries of any number of
requests, interleaved in any order.

1. `never_personal`: a hit only for an anonymous `GET` or `HEAD`.
2. `never_ineligible` and `stored_entries_eligible`: only a shareable page,
   within the size cap, of a path and query within their limits, is stored.
3. `key_separation`: requests for different pages get different keys, given
   SHA 256 collision resistance (an explicit hypothesis, not an axiom);
   `encodeParts_injective` is the pre hash encoding's half.
4. `freshness` and `freshness_stored_before`: after an invalidation of a tag,
   no lookup returns an entry whose versions were read before it.
5. `no_race`: a render that began before an invalidation never stores.
6. `clear_everywhere_misses`: after `clear_everywhere` every page stored
   before it is a miss.
7. `hit_equals_miss`: a hit is the stored page, with the edge cache headers
   the miss that stored it had.
-/

namespace Trovato.PageCache

open Trovato.EdgeCache (Input DecisionInput decisionInput requestMayBeShared)

/-! ## Functions and lists -/

@[simp] theorem upd_same {α β : Type} [DecidableEq α] (f : α → β) (a : α) (b : β) :
    upd f a b a = b := by simp [upd]

theorem upd_other {α β : Type} [DecidableEq α] (f : α → β) {a x : α} (b : β) (h : x ≠ a) :
    upd f a b x = f x := by simp [upd, h]

theorem mem_zip_map {l : List String} {f : String → Nat} {t : String} {v : Nat}
    (h : (t, v) ∈ l.zip (l.map f)) : v = f t := by
  induction l with
  | nil => simp at h
  | cons x xs ih =>
    simp only [List.map_cons, List.zip_cons_cons, List.mem_cons, Prod.mk.injEq] at h
    rcases h with ⟨rfl, rfl⟩ | h
    · rfl
    · exact ih h

theorem mem_zip_of_mem {ts : List String} {vs : List Nat} {t : String}
    (hl : ts.length = vs.length) (ht : t ∈ ts) : ∃ v, (t, v) ∈ ts.zip vs := by
  induction ts generalizing vs with
  | nil => simp at ht
  | cons x xs ih =>
    cases vs with
    | nil => simp at hl
    | cons v vs =>
      simp only [List.mem_cons] at ht
      rcases ht with rfl | ht
      · exact ⟨v, by simp⟩
      · obtain ⟨w, hw⟩ := ih (by simpa using hl) ht
        exact ⟨w, by simp [hw]⟩

/-! ## The version invariant -/

/-- Every stored version is at most the current one, and equals it only if
its tag was last invalidated before the versions were read. -/
def VI (versions : String → Nat) (lastBump : String → Nat) (e : Entry) : Prop :=
  ∀ t v, (t, v) ∈ e.tags.zip e.versions → v ≤ versions t ∧ (v = versions t → lastBump t < e.stamp)

theorem VI_bumpOne {s : State} {e : Entry} (t : String) (h : VI s.versions s.lastBump e) :
    VI (bumpOne s t).versions (bumpOne s t).lastBump e := by
  intro t' v hm
  obtain ⟨h1, h2⟩ := h t' v hm
  by_cases ht : t' = t
  · subst ht
    simp only [bumpOne, upd_same]
    exact ⟨by omega, fun h => by omega⟩
  · simp only [bumpOne, upd_other _ _ ht]
    exact ⟨h1, h2⟩

theorem foldl_bumpOne_fields (ts : List String) (s : State) :
    (ts.foldl bumpOne s).entries = s.entries ∧ (ts.foldl bumpOne s).pending = s.pending ∧
    (ts.foldl bumpOne s).writing = s.writing ∧ (ts.foldl bumpOne s).epoch = s.epoch ∧
    (ts.foldl bumpOne s).purges = s.purges ∧ (ts.foldl bumpOne s).clock = s.clock := by
  induction ts generalizing s with
  | nil => simp
  | cons t ts ih =>
    obtain ⟨h1, h2, h3, h4, h5, h6⟩ := ih (bumpOne s t)
    simp only [List.foldl_cons, h1, h2, h3, h4, h5, h6]
    simp [bumpOne]

theorem foldl_bumpOne_VI (ts : List String) (s : State) (e : Entry)
    (h : VI s.versions s.lastBump e) :
    VI (ts.foldl bumpOne s).versions (ts.foldl bumpOne s).lastBump e := by
  induction ts generalizing s with
  | nil => simpa using h
  | cons t ts ih => exact ih (bumpOne s t) (VI_bumpOne t h)

theorem foldl_bumpOne_lastBump (ts : List String) (s : State) (t : String) :
    ((ts.foldl bumpOne s).lastBump t = s.lastBump t ∧ t ∉ ts) ∨
    ((ts.foldl bumpOne s).lastBump t = s.clock ∧ t ∈ ts) := by
  induction ts generalizing s with
  | nil => simp
  | cons x xs ih =>
    have hc : (bumpOne s x).clock = s.clock := rfl
    rcases ih (bumpOne s x) with ⟨h, hn⟩ | ⟨h, hm⟩
    · by_cases hx : t = x
      · subst hx
        right
        show (xs.foldl bumpOne (bumpOne s t)).lastBump t = s.clock ∧ _
        rw [h]; simp [bumpOne]
      · left
        show (xs.foldl bumpOne (bumpOne s x)).lastBump t = s.lastBump t ∧ _
        rw [h]; simp [bumpOne, upd_other _ _ hx, hx, hn]
    · right
      simp only [List.foldl_cons, h, hc]
      simp [hm]

/-! ## The invariant every reachable state keeps -/

/-- Where a stored entry came from: a pending render of a request with this
key, and a response the store gate accepted, whose status, content type,
language, body and map it holds. -/
def Origin (cfg : Config) (k : Bytes) (e : Entry) : Prop :=
  ∃ p resp, lookupKey p.req = some p.key ∧ p.key = k ∧
    storeGate cfg p resp = some (e.content_type, e.tags) ∧
    e.status = resp.status ∧ e.content_language = resp.content_language ∧
    e.body = resp.body ∧ e.map = resp.map ∧
    resp.body.utf8ByteSize ≤ MAX_BODY_BYTES ∧ e.tags.length ≤ MAX_TAGS

/-- What holds of every entry stored or being stored. -/
def Good (cfg : Config) (s : State) (k : Bytes) (e : Entry) : Prop :=
  Origin cfg k e ∧ SITE ∈ e.tags ∧ e.stamp < s.clock ∧ VI s.versions s.lastBump e

/-- The invariant. -/
structure Inv (cfg : Config) (s : State) : Prop where
  lastBump_lt : ∀ t, s.lastBump t < s.clock
  pending_ok : ∀ rid p, s.pending rid = some p →
    lookupKey p.req = some p.key ∧ p.head = p.req.head ∧ p.purges ≤ s.purges
  entries_ok : ∀ k e, s.entries k = some e → Good cfg s k e
  writing_ok : ∀ rid k e, s.writing rid = some (k, e) → Good cfg s k e

theorem inv_init (cfg : Config) : Inv cfg init where
  lastBump_lt := by intro t; simp [init]
  pending_ok := by intro rid p h; simp [init] at h
  entries_ok := by intro k e h; simp [init] at h
  writing_ok := by intro rid k e h; simp [init] at h

theorem good_tick {cfg : Config} {s : State} {k : Bytes} {e : Entry} (h : Good cfg s k e) :
    Good cfg (tick s) k e := by
  obtain ⟨h1, h2, h3, h4⟩ := h
  exact ⟨h1, h2, by simp [tick]; omega, h4⟩

theorem pageTags_site (tags : List String) : SITE ∈ pageTags tags := by
  unfold pageTags; split <;> simp_all

theorem storeGate_tags {cfg : Config} {p : Pending} {resp : Response} {ct : String}
    {tags : List String} (h : storeGate cfg p resp = some (ct, tags)) :
    tags = pageTags resp.tags := by
  unfold storeGate at h
  simp only at h
  split at h; · simp at h
  split at h; · simp at h
  split at h; · simp at h
  split at h; · simp at h
  split at h
  · simp at h
  · split at h; · simp at h
    split at h; · simp at h
    simp only [Option.some.injEq, Prod.mk.injEq] at h
    exact h.2.symm

/-- Each step keeps the invariant. -/
theorem inv_step (cfg : Config) (s : State) (ev : Event) (h : Inv cfg s) :
    Inv cfg (step cfg s ev).1 := by
  cases ev with
  | lookup rid r =>
    simp only [step]
    split
    · exact ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
        fun rid p hp => h.pending_ok rid p hp,
        fun k e he => good_tick (h.entries_ok k e he),
        fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
    · rename_i k hk
      split
      · refine ⟨fun t => by have := h.lastBump_lt t; simp [tick, beginRender]; omega, ?_,
          fun k e he => good_tick (h.entries_ok k e he),
          fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
        intro rid' p hp
        simp only [tick, beginRender] at hp
        by_cases hr : rid' = rid
        · subst hr; simp at hp; subst hp; exact ⟨hk, rfl, Nat.le_refl _⟩
        · rw [upd_other _ _ hr] at hp; exact h.pending_ok rid' p hp
      · split
        · exact ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
            fun rid p hp => h.pending_ok rid p hp,
            fun k e he => good_tick (h.entries_ok k e he),
            fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
        · refine ⟨fun t => by have := h.lastBump_lt t; simp [tick, beginRender]; omega, ?_, ?_,
            fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
          · intro rid' p hp
            simp only [tick, beginRender] at hp
            by_cases hr : rid' = rid
            · subst hr; simp at hp; subst hp; exact ⟨hk, rfl, Nat.le_refl _⟩
            · rw [upd_other _ _ hr] at hp; exact h.pending_ok rid' p hp
          · intro k' e' he
            simp only [tick, beginRender] at he
            by_cases hkk : k' = k
            · subst hkk; simp at he
            · rw [upd_other _ _ hkk] at he
              exact good_tick (h.entries_ok k' e' he)
  | store rid resp ep =>
    simp only [step]
    split
    · exact ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
        fun rid p hp => h.pending_ok rid p hp,
        fun k e he => good_tick (h.entries_ok k e he),
        fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
    · rename_i p hp
      have hpend : ∀ rid' p', upd s.pending rid none rid' = some p' →
          lookupKey p'.req = some p'.key ∧ p'.head = p'.req.head ∧ p'.purges ≤ s.purges := by
        intro rid' p' hp'
        by_cases hr : rid' = rid
        · subst hr; simp at hp'
        · rw [upd_other _ _ hr] at hp'; exact h.pending_ok rid' p' hp'
      split
      · exact ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
          fun rid p hp => by simpa [tick] using hpend rid p (by simpa [tick] using hp),
          fun k e he => good_tick (h.entries_ok k e he),
          fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
      · rename_i ct tags hg
        split
        · exact ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
            fun rid p hp => by simpa [tick] using hpend rid p (by simpa [tick] using hp),
            fun k e he => good_tick (h.entries_ok k e he),
            fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
        · rename_i hsize
          simp only [not_or, Nat.not_lt] at hsize
          split
          · exact ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
              fun rid p hp => by simpa [tick] using hpend rid p (by simpa [tick] using hp),
              fun k e he => good_tick (h.entries_ok k e he),
              fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
          · refine ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
              fun rid p hp => by simpa [tick] using hpend rid p (by simpa [tick] using hp),
              fun k e he => good_tick (h.entries_ok k e he), ?_⟩
            intro rid' k' e' he
            simp only [tick] at he
            by_cases hr : rid' = rid
            · subst hr
              simp only [upd_same, Option.some.injEq, Prod.mk.injEq] at he
              obtain ⟨rfl, rfl⟩ := he
              obtain ⟨hk, -, -⟩ := h.pending_ok rid' p hp
              have htags := storeGate_tags hg
              refine ⟨⟨p, resp, hk, rfl, hg, rfl, rfl, rfl, rfl, by omega, by dsimp only; omega⟩, ?_, ?_, ?_⟩
              · rw [htags]; exact pageTags_site _
              · simp [tick]
              · intro t v hm
                have := mem_zip_map hm
                exact ⟨by simp [this, tick], fun _ => h.lastBump_lt t⟩
            · rw [upd_other _ _ hr] at he
              exact good_tick (h.writing_ok rid' k' e' he)
  | commit rid =>
    simp only [step]
    split
    · exact ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
        fun rid p hp => h.pending_ok rid p hp,
        fun k e he => good_tick (h.entries_ok k e he),
        fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
    · rename_i k e hw
      refine ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
        fun rid p hp => h.pending_ok rid p hp, ?_, ?_⟩
      · intro k' e' he
        simp only [tick] at he
        by_cases hkk : k' = k
        · subst hkk
          simp only [upd_same, Option.some.injEq] at he
          subst he
          exact good_tick (h.writing_ok rid k' _ hw)
        · rw [upd_other _ _ hkk] at he
          exact good_tick (h.entries_ok k' e' he)
      · intro rid' k' e' he
        simp only [tick] at he
        by_cases hr : rid' = rid
        · subst hr; simp at he
        · rw [upd_other _ _ hr] at he
          exact good_tick (h.writing_ok rid' k' e' he)
  | invalidate tags all =>
    simp only [step]
    obtain ⟨fe, fp, fw, -, -, fc⟩ := foldl_bumpOne_fields (bumped tags all) s
    have goodF : ∀ k e, Good cfg s k e →
        Good cfg (tick { (bumped tags all).foldl bumpOne s with purges := s.purges + 1 }) k e := by
      intro k e ⟨h1, h2, h3, h4⟩
      exact ⟨h1, h2, by simp [tick, fc]; omega, foldl_bumpOne_VI _ s e h4⟩
    refine ⟨?_, ?_, ?_, ?_⟩
    · intro t
      have := h.lastBump_lt t
      simp only [tick, fc]
      rcases foldl_bumpOne_lastBump (bumped tags all) s t with ⟨h', -⟩ | ⟨h', -⟩ <;>
        rw [h'] <;> omega
    · intro rid p hp
      simp only [tick, fp] at hp
      obtain ⟨a, b, c⟩ := h.pending_ok rid p hp
      exact ⟨a, b, by simp [tick]; omega⟩
    · intro k e he
      simp only [tick, fe] at he
      exact goodF k e (h.entries_ok k e he)
    · intro rid k e he
      simp only [tick, fw] at he
      exact goodF k e (h.writing_ok rid k e he)
  | expire k =>
    simp only [step]
    refine ⟨fun t => by have := h.lastBump_lt t; simp [tick]; omega,
      fun rid p hp => h.pending_ok rid p hp, ?_,
      fun rid k e he => good_tick (h.writing_ok rid k e he)⟩
    intro k' e' he
    simp only [tick] at he
    by_cases hkk : k' = k
    · subst hkk; simp at he
    · rw [upd_other _ _ hkk] at he
      exact good_tick (h.entries_ok k' e' he)

theorem inv_exec (cfg : Config) (s : State) (evs : List Event) (h : Inv cfg s) :
    Inv cfg (exec cfg s evs) := by
  induction evs generalizing s with
  | nil => exact h
  | cons ev evs ih => exact ih _ (inv_step cfg s ev h)

theorem inv_reachable (cfg : Config) (evs : List Event) : Inv cfg (exec cfg init evs) :=
  inv_exec cfg init evs (inv_init cfg)

theorem exec_append (cfg : Config) (s : State) (a b : List Event) :
    exec cfg s (a ++ b) = exec cfg (exec cfg s a) b := by
  induction a generalizing s with
  | nil => rfl
  | cons ev evs ih => exact ih _

/-! ## Monotone counters -/

theorem clock_step (cfg : Config) (s : State) (ev : Event) :
    (step cfg s ev).1.clock = s.clock + 1 := by
  cases ev with
  | lookup rid r =>
    simp only [step]; split
    · rfl
    · split
      · rfl
      · split <;> rfl
  | store rid resp ep =>
    simp only [step]; split
    · rfl
    · split
      · rfl
      · split
        · rfl
        · split <;> rfl
  | commit rid => simp only [step]; split <;> rfl
  | invalidate tags all => simp [step, tick, (foldl_bumpOne_fields _ _).2.2.2.2.2]
  | expire k => rfl

theorem purges_step (cfg : Config) (s : State) (ev : Event) :
    s.purges ≤ (step cfg s ev).1.purges := by
  cases ev with
  | lookup rid r =>
    simp only [step]; split
    · simp [tick]
    · split
      · simp [tick, beginRender]
      · split <;> simp [tick, beginRender]
  | store rid resp ep =>
    simp only [step]; split
    · simp [tick]
    · split
      · simp [tick]
      · split
        · simp [tick]
        · split <;> simp [tick]
  | commit rid => simp only [step]; split <;> simp [tick]
  | invalidate tags all => simp [step, tick]
  | expire k => simp [step, tick]

theorem purges_exec (cfg : Config) (s : State) (evs : List Event) :
    s.purges ≤ (exec cfg s evs).purges := by
  induction evs generalizing s with
  | nil => exact Nat.le_refl _
  | cons ev evs ih => exact Nat.le_trans (purges_step cfg s ev) (ih _)

theorem purges_exec_invalidate (cfg : Config) (s : State) (evs : List Event)
    (tags : List String) (all : Bool) (hm : Event.invalidate tags all ∈ evs) :
    s.purges < (exec cfg s evs).purges := by
  induction evs generalizing s with
  | nil => simp at hm
  | cons ev evs ih =>
    simp only [List.mem_cons] at hm
    rcases hm with rfl | hm
    · have := purges_exec cfg (step cfg s (.invalidate tags all)).1 evs
      simp only [step, tick] at this
      exact Nat.lt_of_lt_of_le (Nat.lt_succ_self _) this
    · exact Nat.lt_of_le_of_lt (purges_step cfg s ev) (ih _ hm)

theorem lastBump_step (cfg : Config) (s : State) (ev : Event) (h : Inv cfg s) (t : String) :
    s.lastBump t ≤ (step cfg s ev).1.lastBump t := by
  cases ev with
  | lookup rid r =>
    simp only [step]; split
    · simp [tick]
    · split
      · simp [tick, beginRender]
      · split <;> simp [tick, beginRender]
  | store rid resp ep =>
    simp only [step]; split
    · simp [tick]
    · split
      · simp [tick]
      · split
        · simp [tick]
        · split <;> simp [tick]
  | commit rid => simp only [step]; split <;> simp [tick]
  | invalidate tags all =>
    simp only [step, tick]
    have := h.lastBump_lt t
    rcases foldl_bumpOne_lastBump (bumped tags all) s t with ⟨h', -⟩ | ⟨h', -⟩ <;>
      rw [h'] <;> omega
  | expire k => simp [step, tick]

theorem lastBump_exec (cfg : Config) (s : State) (evs : List Event) (h : Inv cfg s)
    (t : String) : s.lastBump t ≤ (exec cfg s evs).lastBump t := by
  induction evs generalizing s with
  | nil => exact Nat.le_refl _
  | cons ev evs ih =>
    exact Nat.le_trans (lastBump_step cfg s ev h t) (ih _ (inv_step cfg s ev h))

/-! ## The lookup -/

theorem lookupKey_some {r : Request} {k : Bytes} (h : lookupKey r = some k) :
    requestMayBeShared r.get_or_head r.has_session_cookie r.has_authorization = true ∧
    ∃ host, r.host = some host ∧ host ≠ [] ∧ r.tenant_from_header = false ∧
      keyPreimage r.tenant r.https host (keyPath r) r.query = some k := by
  unfold lookupKey at h
  split at h
  · simp at h
  · rename_i hg
    refine ⟨by simpa using hg, ?_⟩
    split at h
    · simp at h
    · simp at h
    · rename_i host hh hne
      split at h
      · simp at h
      · rename_i ht
        exact ⟨host, hne, fun he => hh he, by simpa using ht, h⟩

/-- A lookup that hits served an entry stored under the request's key, and
found it fresh. -/
theorem hit_entry {cfg : Config} {s : State} {rid : Nat} {r : Request} {e : Entry}
    (h : (step cfg s (.lookup rid r)).2 = .hit e) :
    ∃ k, lookupKey r = some k ∧ s.entries k = some e ∧ fresh s e = true := by
  simp only [step] at h
  split at h
  · simp at h
  · rename_i k hk
    split at h
    · simp at h
    · rename_i e' he'
      split at h
      · rename_i hf
        simp only [Output.hit.injEq] at h
        subst h
        exact ⟨k, hk, he', hf⟩
      · simp at h

/-! ## 1. Never personal -/

/-- Lookup returns a stored entry only for a `GET` or `HEAD` request with no session cookie and no `Authorization`. -/
theorem never_personal (cfg : Config) (s : State) (rid : Nat) (r : Request) (e : Entry)
    (h : (step cfg s (.lookup rid r)).2 = .hit e) :
    r.get_or_head = true ∧ r.has_session_cookie = false ∧ r.has_authorization = false := by
  obtain ⟨k, hk, -, -⟩ := hit_entry h
  have := (lookupKey_some hk).1
  simp only [requestMayBeShared, Bool.and_eq_true, Bool.not_eq_true'] at this
  exact ⟨this.1.1, this.1.2, this.2⟩

/-! ## 2. Never ineligible -/

theorem keyPreimage_some {tenant : Bytes} {https : Bool} {host path query k : Bytes}
    (h : keyPreimage tenant https host path query = some k) :
    path.length ≤ MAX_PATH_BYTES ∧ query.length ≤ MAX_QUERY_BYTES ∧
    k = encodeParts [tenant, schemeBytes https, lowerBytes host, path, query] := by
  unfold keyPreimage at h
  split at h
  · simp at h
  · rename_i hn
    simp only [Option.some.injEq] at h
    exact ⟨by omega, by omega, h.symm⟩

theorem path_le_keyPath (r : Request) : r.path.length ≤ (keyPath r).length := by
  unfold keyPath; split <;> simp; omega

/-- What the store gate passing means. -/
theorem storeGate_some {cfg : Config} {p : Pending} {resp : Response} {ct : String}
    {tags : List String} (h : storeGate cfg p resp = some (ct, tags)) :
    p.head = false ∧
    (decisionInput (edgeInput cfg p.req resp)).couldBeShared = true ∧
    (decisionInput (edgeInput cfg p.req resp)).handler_set_cache_control = false ∧
    resp.sandboxed = false ∧ (EdgeCache.prepare (edgeInput cfg p.req resp)).2 = [] ∧
    resp.content_type = some ct ∧ resp.size_known = true ∧
    resp.body.utf8ByteSize ≤ MAX_BODY_BYTES ∧ resp.body_utf8 = true ∧ tags = pageTags resp.tags := by
  unfold storeGate at h
  simp only at h
  split at h; · simp at h
  rename_i hhead
  split at h; · simp at h
  rename_i hpc
  split at h; · simp at h
  rename_i hsb
  split at h; · simp at h
  rename_i hv
  split at h
  · simp at h
  · rename_i ct' hct
    split at h; · simp at h
    rename_i hsz
    split at h; · simp at h
    rename_i hu
    simp only [Option.some.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    simp only [DecisionInput.pageCacheable, Bool.and_eq_true, Bool.not_eq_true',
      Bool.not_eq_false] at hpc
    refine ⟨by simpa using hhead, hpc.1, hpc.2, by simpa using hsb, by simpa using hv, hct,
      by simp at hsz; exact hsz.1, by simp at hsz; omega, by simpa using hu, rfl⟩

/-- An entry is stored only when the full shareability rule passes, the body is within the cap, and the path and query are within their limits. -/
theorem never_ineligible (cfg : Config) (evs : List Event) (rid : Nat) (resp : Response)
    (ep : String) (h : (step cfg (exec cfg init evs) (.store rid resp ep)).2 = .stored true) :
    ∃ p, (exec cfg init evs).pending rid = some p ∧
      (decisionInput (edgeInput cfg p.req resp)).couldBeShared = true ∧
      (decisionInput (edgeInput cfg p.req resp)).handler_set_cache_control = false ∧
      resp.size_known = true ∧ resp.body.utf8ByteSize ≤ MAX_BODY_BYTES ∧
      p.req.path.length ≤ MAX_PATH_BYTES ∧ (keyPath p.req).length ≤ MAX_PATH_BYTES ∧
      p.req.query.length ≤ MAX_QUERY_BYTES := by
  have hinv := inv_reachable cfg evs
  simp only [step] at h
  split at h
  · simp at h
  · rename_i p hp
    split at h
    · simp at h
    · rename_i ct tags hg
      obtain ⟨-, h1, h2, -, -, -, h3, h4, -⟩ := storeGate_some hg
      obtain ⟨hk, -, -⟩ := hinv.pending_ok rid p hp
      obtain ⟨-, host, -, -, -, hpre⟩ := lookupKey_some hk
      obtain ⟨hpath, hq, -⟩ := keyPreimage_some hpre
      exact ⟨p, hp, h1, h2, h3, h4, Nat.le_trans (path_le_keyPath _) hpath, hpath, hq⟩

/-- Every entry in the cache passed the store gate: the full shareability rule, the size cap, and the path and query limits. -/
theorem stored_entries_eligible (cfg : Config) (evs : List Event) (k : Bytes) (e : Entry)
    (h : (exec cfg init evs).entries k = some e) :
    ∃ (p : Pending) (resp : Response), p.key = k ∧
      (decisionInput (edgeInput cfg p.req resp)).couldBeShared = true ∧
      (decisionInput (edgeInput cfg p.req resp)).handler_set_cache_control = false ∧
      resp.size_known = true ∧ resp.body.utf8ByteSize ≤ MAX_BODY_BYTES ∧ e.body = resp.body ∧
      p.req.path.length ≤ MAX_PATH_BYTES ∧ p.req.query.length ≤ MAX_QUERY_BYTES := by
  obtain ⟨⟨p, resp, hk, hpk, hg, -, -, hb, -, -, -⟩, -⟩ := (inv_reachable cfg evs).entries_ok k e h
  obtain ⟨-, h1, h2, -, -, -, h3, h4, -⟩ := storeGate_some hg
  obtain ⟨-, host, -, -, -, hpre⟩ := lookupKey_some hk
  obtain ⟨hpath, hq, -⟩ := keyPreimage_some hpre
  exact ⟨p, resp, hpk, h1, h2, h3, h4, hb, Nat.le_trans (path_le_keyPath _) hpath, hq⟩

/-! ## 3. Key separation -/

theorem be8_length (n : Nat) : (be8 n).length = 8 := rfl

theorem be8_injective {a b : Nat} (ha : a < 2^64) (hb : b < 2^64) (h : be8 a = be8 b) :
    a = b := by
  simp only [be8, List.cons.injEq, and_true] at h
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8⟩ := h
  simp only [Nat.reducePow] at *
  omega

/-- The pre hash encoding is injective: parts each shorter than `2^64` bytes
are read back from their encoding. -/
theorem encodeParts_injective : ∀ (ps qs : List Bytes), ps.length = qs.length →
    (∀ p ∈ ps, p.length < 2^64) → (∀ q ∈ qs, q.length < 2^64) →
    encodeParts ps = encodeParts qs → ps = qs
  | [], [], _, _, _, _ => rfl
  | [], _ :: _, hl, _, _, _ => by simp at hl
  | _ :: _, [], hl, _, _, _ => by simp at hl
  | p :: ps, q :: qs, hl, hp, hq, h => by
    simp only [encodeParts, encodePart, List.append_assoc] at h
    obtain ⟨h8, hrest⟩ := List.append_inj h (by simp [be8_length])
    have hlen : p.length = q.length :=
      be8_injective (hp p (by simp)) (hq q (by simp)) h8
    obtain ⟨hpq, hrest⟩ := List.append_inj hrest hlen
    subst hpq
    have := encodeParts_injective ps qs (by simpa using hl)
      (fun x hx => hp x (by simp [hx])) (fun x hx => hq x (by simp [hx]))
      (List.append_cancel_left hrest)
    rw [this]

theorem lowerBytes_length (s : Bytes) : (lowerBytes s).length = s.length := by
  simp [lowerBytes]

theorem schemeBytes_injective {a b : Bool} (h : schemeBytes a = schemeBytes b) : a = b := by
  cases a <;> cases b <;> simp_all [schemeBytes]

/-- Two requests that differ in tenant, resolved scheme, host (ignoring case), path or raw query get different keys, assuming SHA 256 is collision resistant. -/
theorem key_separation {α : Type} (sha256 : Bytes → α)
    (collision_resistant : ∀ a b, sha256 a = sha256 b → a = b)
    (r₁ r₂ : Request) (k₁ k₂ host₁ host₂ : Bytes)
    (hk₁ : lookupKey r₁ = some k₁) (hk₂ : lookupKey r₂ = some k₂)
    (hh₁ : r₁.host = some host₁) (hh₂ : r₂.host = some host₂)
    (bounded : r₁.tenant.length < 2^64 ∧ r₂.tenant.length < 2^64 ∧
      host₁.length < 2^64 ∧ host₂.length < 2^64)
    (differ : r₁.tenant ≠ r₂.tenant ∨ r₁.https ≠ r₂.https ∨
      lowerBytes host₁ ≠ lowerBytes host₂ ∨ keyPath r₁ ≠ keyPath r₂ ∨ r₁.query ≠ r₂.query) :
    sha256 k₁ ≠ sha256 k₂ := by
  intro heq
  have hkk := collision_resistant _ _ heq
  obtain ⟨-, h₁, hh₁', -, -, hp₁⟩ := lookupKey_some hk₁
  obtain ⟨-, h₂, hh₂', -, -, hp₂⟩ := lookupKey_some hk₂
  rw [hh₁] at hh₁'; rw [hh₂] at hh₂'
  simp only [Option.some.injEq] at hh₁' hh₂'
  subst hh₁' hh₂'
  obtain ⟨pa₁, qa₁, e₁⟩ := keyPreimage_some hp₁
  obtain ⟨pa₂, qa₂, e₂⟩ := keyPreimage_some hp₂
  subst e₁ e₂
  have hs : ∀ b, (schemeBytes b).length < 2^64 := by
    intro b; cases b <;> simp [schemeBytes]
  have := encodeParts_injective
    [r₁.tenant, schemeBytes r₁.https, lowerBytes host₁, keyPath r₁, r₁.query]
    [r₂.tenant, schemeBytes r₂.https, lowerBytes host₂, keyPath r₂, r₂.query] rfl
    (by
      intro x hx
      simp only [List.mem_cons, List.not_mem_nil, or_false] at hx
      rcases hx with rfl | rfl | rfl | rfl | rfl
      · exact bounded.1
      · exact hs _
      · rw [lowerBytes_length]; exact bounded.2.2.1
      · simp only [MAX_PATH_BYTES] at pa₁; omega
      · simp only [MAX_QUERY_BYTES] at qa₁; omega)
    (by
      intro x hx
      simp only [List.mem_cons, List.not_mem_nil, or_false] at hx
      rcases hx with rfl | rfl | rfl | rfl | rfl
      · exact bounded.2.1
      · exact hs _
      · rw [lowerBytes_length]; exact bounded.2.2.2
      · simp only [MAX_PATH_BYTES] at pa₂; omega
      · simp only [MAX_QUERY_BYTES] at qa₂; omega)
    hkk
  simp only [List.cons.injEq, and_true] at this
  obtain ⟨t, sc, ho, pa, q⟩ := this
  rcases differ with d | d | d | d | d
  · exact d t
  · exact d (schemeBytes_injective sc)
  · exact d ho
  · exact d pa
  · exact d q

/-! ## 4. Freshness -/

theorem foldl_bumpOne_lastBump_mem (ts : List String) (s : State) (t : String) (h : t ∈ ts) :
    (ts.foldl bumpOne s).lastBump t = s.clock := by
  rcases foldl_bumpOne_lastBump ts s t with ⟨-, hn⟩ | ⟨h', -⟩
  · exact absurd h hn
  · exact h'

/-- Once an invalidation of tag `t` has completed, no later lookup returns an entry carrying `t` whose versions were read before it. -/
theorem freshness (cfg : Config) (evs₁ evs₂ : List Event) (tags : List String) (all : Bool)
    (t : String) (ht : t ∈ bumped tags all) (rid : Nat) (r : Request) (e : Entry)
    (h : (step cfg (exec cfg init (evs₁ ++ [.invalidate tags all] ++ evs₂)) (.lookup rid r)).2
      = .hit e)
    (hte : t ∈ e.tags) :
    (exec cfg init evs₁).clock < e.stamp := by
  let s₁ := exec cfg init evs₁
  let s₂ := (step cfg s₁ (.invalidate tags all)).1
  have hs₂ : exec cfg init (evs₁ ++ [.invalidate tags all]) = s₂ := by
    rw [exec_append]; rfl
  have hinv₁ : Inv cfg s₁ := inv_reachable cfg evs₁
  have hinv₂ : Inv cfg s₂ := inv_step cfg s₁ _ hinv₁
  have hb : s₂.lastBump t = s₁.clock := by
    show (tick { (bumped tags all).foldl bumpOne s₁ with purges := s₁.purges + 1 }).lastBump t
      = s₁.clock
    simp only [tick]
    exact foldl_bumpOne_lastBump_mem _ _ _ ht
  rw [exec_append, hs₂] at h
  let s₃ := exec cfg s₂ evs₂
  have hinv₃ : Inv cfg s₃ := inv_exec cfg s₂ evs₂ hinv₂
  have hmono : s₂.lastBump t ≤ s₃.lastBump t := lastBump_exec cfg s₂ evs₂ hinv₂ t
  obtain ⟨k, -, he, hf⟩ := hit_entry h
  obtain ⟨-, -, -, hvi⟩ := hinv₃.entries_ok k e he
  simp only [fresh, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq, List.all_eq_true] at hf
  obtain ⟨⟨⟨⟨-, hlen⟩, -⟩, -⟩, hall⟩ := hf
  obtain ⟨v, hv⟩ := mem_zip_of_mem hlen hte
  have heq : s₃.versions t = v := by simpa using hall _ hv
  have := (hvi t v hv).2 heq.symm
  show s₁.clock < e.stamp
  omega

/-- Once an invalidation of tag `t` has completed, no later lookup returns an entry stored, or decided and not yet written, before it that carries `t`. -/
theorem freshness_stored_before (cfg : Config) (evs₁ evs₂ : List Event) (tags : List String)
    (all : Bool) (t : String) (ht : t ∈ bumped tags all) (rid : Nat) (r : Request)
    (e e₀ : Entry)
    (before : (∃ k, (exec cfg init evs₁).entries k = some e₀) ∨
      (∃ rid' k, (exec cfg init evs₁).writing rid' = some (k, e₀)))
    (h : (step cfg (exec cfg init (evs₁ ++ [.invalidate tags all] ++ evs₂)) (.lookup rid r)).2
      = .hit e)
    (hte : t ∈ e.tags) : e ≠ e₀ := by
  have hlt := freshness cfg evs₁ evs₂ tags all t ht rid r e h hte
  have hinv := inv_reachable cfg evs₁
  have hst : e₀.stamp < (exec cfg init evs₁).clock := by
    rcases before with ⟨k, hk⟩ | ⟨rid', k, hk⟩
    · exact (hinv.entries_ok k e₀ hk).2.2.1
    · exact (hinv.writing_ok rid' k e₀ hk).2.2.1
  intro heq
  subst heq
  omega

/-! ## 5. No race -/

/-- The request a step belongs to, if any. -/
def Event.rid? : Event → Option Nat
  | .lookup rid _ => some rid
  | .store rid _ _ => some rid
  | .commit rid => some rid
  | .invalidate _ _ => none
  | .expire _ => none

theorem pending_step_other (cfg : Config) (s : State) (ev : Event) (rid : Nat)
    (h : ev.rid? ≠ some rid) : (step cfg s ev).1.pending rid = s.pending rid := by
  cases ev with
  | lookup rid' r =>
    have hr : rid ≠ rid' := fun he => h (by simp [Event.rid?, he])
    simp only [step]; split
    · rfl
    · split
      · simp [tick, beginRender, upd_other _ _ hr]
      · split
        · rfl
        · simp [tick, beginRender, upd_other _ _ hr]
  | store rid' resp ep =>
    have hr : rid ≠ rid' := fun he => h (by simp [Event.rid?, he])
    simp only [step]; split
    · rfl
    · split
      · simp [tick, upd_other _ _ hr]
      · split
        · simp [tick, upd_other _ _ hr]
        · split <;> simp [tick, upd_other _ _ hr]
  | commit rid' => simp only [step]; split <;> rfl
  | invalidate tags all => simp [step, tick, (foldl_bumpOne_fields _ _).2.1]
  | expire k => rfl

theorem pending_exec_other (cfg : Config) (s : State) (evs : List Event) (rid : Nat)
    (h : ∀ ev ∈ evs, ev.rid? ≠ some rid) : (exec cfg s evs).pending rid = s.pending rid := by
  induction evs generalizing s with
  | nil => rfl
  | cons ev evs ih =>
    show (exec cfg (step cfg s ev).1 evs).pending rid = s.pending rid
    rw [ih _ (fun e he => h e (by simp [he]))]
    exact pending_step_other cfg s ev rid (h ev (by simp))

/-- A store never succeeds when a purge happened since its render began. -/
theorem store_refused_after_purge (cfg : Config) (s : State) (rid : Nat) (p : Pending)
    (resp : Response) (ep : String) (hp : s.pending rid = some p) (hne : s.purges ≠ p.purges) :
    (step cfg s (.store rid resp ep)).2 = .stored false := by
  simp only [step, hp]
  split
  · rfl
  · split
    · rfl
    · simp only [ne_eq] at hne
      simp [hne]

/-- For any interleaving, a render that began before an invalidation which completes before its store never stores. -/
theorem no_race (cfg : Config) (evs₁ evs₂ : List Event) (rid : Nat) (r : Request)
    (resp : Response) (ep : String) (tags : List String) (all : Bool)
    (hmiss : (step cfg (exec cfg init evs₁) (.lookup rid r)).2 = .miss)
    (hother : ∀ ev ∈ evs₂, ev.rid? ≠ some rid)
    (hinv : Event.invalidate tags all ∈ evs₂) :
    (step cfg (exec cfg init (evs₁ ++ [.lookup rid r] ++ evs₂)) (.store rid resp ep)).2
      = .stored false := by
  rw [exec_append, exec_append]
  generalize exec cfg init evs₁ = s₀ at hmiss ⊢
  -- The miss began a render recording the purge counter it read.
  have hpend : ∃ p, (step cfg s₀ (.lookup rid r)).1.pending rid = some p ∧
      p.purges = s₀.purges := by
    cases hk : lookupKey r with
    | none => simp [step, hk] at hmiss
    | some k =>
      cases he : s₀.entries k with
      | none =>
        exact ⟨{ key := k, purges := s₀.purges, head := r.head, req := r },
          by simp [step, hk, he, tick, beginRender], rfl⟩
      | some e =>
        cases hf : fresh s₀ e with
        | true => simp [step, hk, he, hf] at hmiss
        | false =>
          exact ⟨{ key := k, purges := s₀.purges, head := r.head, req := r },
            by simp [step, hk, he, hf, tick, beginRender], rfl⟩
  obtain ⟨p, hp, hpp⟩ := hpend
  apply store_refused_after_purge cfg _ rid p resp ep
  · show (exec cfg (step cfg s₀ (.lookup rid r)).1 evs₂).pending rid = some p
    rw [pending_exec_other cfg _ evs₂ rid hother]; exact hp
  · have h1 := purges_exec_invalidate cfg (step cfg s₀ (.lookup rid r)).1 evs₂ tags all hinv
    have h2 := purges_step cfg s₀ (.lookup rid r)
    show (exec cfg (step cfg s₀ (.lookup rid r)).1 evs₂).purges ≠ p.purges
    omega

/-! ## 6. Clear everything -/

/-- After `clear_everywhere`, every entry stored before it is a miss: a later hit is always of an entry whose versions were read after it began. -/
theorem clear_everywhere_misses (cfg : Config) (evs₁ between evs₂ : List Event) (rid : Nat)
    (r : Request) (e : Entry)
    (h : (step cfg (exec cfg init (evs₁ ++ clearEverywhere between ++ evs₂)) (.lookup rid r)).2
      = .hit e) :
    (exec cfg init evs₁).clock < e.stamp := by
  have hl : evs₁ ++ clearEverywhere between ++ evs₂ =
      evs₁ ++ [.invalidate [] true] ++ (between ++ [.invalidate [] true] ++ evs₂) := by
    simp [clearEverywhere]
  rw [hl] at h
  have hinv := inv_reachable cfg (evs₁ ++ [.invalidate [] true] ++
    (between ++ [.invalidate [] true] ++ evs₂))
  obtain ⟨k, -, he, -⟩ := hit_entry h
  have hsite := (hinv.entries_ok k e he).2.1
  exact freshness cfg evs₁ _ [] true SITE (by simp [bumped]) rid r e h hsite

/-- After `clear_everywhere`, no entry stored, or being stored, before it is ever served again. -/
theorem clear_everywhere_stored_before (cfg : Config) (evs₁ between evs₂ : List Event)
    (rid : Nat) (r : Request) (e e₀ : Entry)
    (before : (∃ k, (exec cfg init evs₁).entries k = some e₀) ∨
      (∃ rid' k, (exec cfg init evs₁).writing rid' = some (k, e₀)))
    (h : (step cfg (exec cfg init (evs₁ ++ clearEverywhere between ++ evs₂)) (.lookup rid r)).2
      = .hit e) : e ≠ e₀ := by
  have hlt := clear_everywhere_misses cfg evs₁ between evs₂ rid r e h
  have hinv := inv_reachable cfg evs₁
  have hst : e₀.stamp < (exec cfg init evs₁).clock := by
    rcases before with ⟨k, hk⟩ | ⟨rid', k, hk⟩
    · exact (hinv.entries_ok k e₀ hk).2.2.1
    · exact (hinv.writing_ok rid' k e₀ hk).2.2.1
  intro heq
  subst heq
  omega

/-! ## 7. Hit equals miss -/

theorem hitInput_prepare (cfg : Config) (r : Request) (e : Entry) :
    EdgeCache.prepare (hitInput cfg r e) = ([], []) := by
  simp [EdgeCache.prepare, EdgeCache.handlerLines, hitInput]

/-- The edge cache layer leaves the same headers on a response the store gate
accepted as on the hit that serves the entry stored from it. -/
theorem layer_hit_eq_miss (cfg : Config) (p : Pending) (resp : Response) (r : Request)
    (e : Entry) (hr : requestMayBeShared r.get_or_head r.has_session_cookie r.has_authorization)
    (hg : storeGate cfg p resp = some (e.content_type, e.tags)) (hs : e.status = resp.status) :
    EdgeCache.layer (edgeInput cfg p.req resp) = EdgeCache.layer (hitInput cfg r e) := by
  obtain ⟨-, hsh, hset, -, hv, hct, -, -, -, -⟩ := storeGate_some hg
  have hcc : (EdgeCache.prepare (edgeInput cfg p.req resp)).1 = [] := by
    simpa [decisionInput] using hset
  have hdi : decisionInput (edgeInput cfg p.req resp) = decisionInput (hitInput cfg r e) := by
    simp only [DecisionInput.couldBeShared, DecisionInput.requestPart, DecisionInput.responsePart,
      requestMayBeShared, Bool.and_eq_true, Bool.not_eq_true'] at hsh
    simp only [requestMayBeShared, Bool.and_eq_true, Bool.not_eq_true'] at hr
    simp only [decisionInput, hitInput_prepare, hcc] at hsh ⊢
    simp only [edgeInput, hitInput] at hsh ⊢
    simp only [hct, Option.map_some, Option.getD_some, hs] at hsh ⊢
    obtain ⟨⟨⟨h1, h2⟩, h3⟩, ⟨⟨⟨h4, h5⟩, h6⟩, h7⟩⟩ := hsh
    simp [h1, h2, h3, h6, h7, hr.1.1, hr.1.2, hr.2]
  unfold EdgeCache.layer
  rw [hdi, hitInput_prepare, hcc, hv]
  rfl

/-- A hit returns the stored status, content type, content language and body, and records the stored tags, so the edge cache emits the same headers as on the miss that stored it. -/
theorem hit_equals_miss (cfg : Config) (evs : List Event) (rid : Nat) (r : Request) (e : Entry)
    (h : (step cfg (exec cfg init evs) (.lookup rid r)).2 = .hit e) :
    ∃ (k : Bytes) (p : Pending) (resp : Response), lookupKey r = some k ∧ (exec cfg init evs).entries k = some e ∧
      lookupKey p.req = some k ∧
      e.status = resp.status ∧ resp.content_type = some e.content_type ∧
      e.content_language = resp.content_language ∧ e.body = resp.body ∧ e.map = resp.map ∧
      (∀ t, headerTags e.tags t ↔ headerTags resp.tags t) ∧
      EdgeCache.layer (edgeInput cfg p.req resp) = EdgeCache.layer (hitInput cfg r e) := by
  obtain ⟨k, hk, he, -⟩ := hit_entry h
  obtain ⟨⟨p, resp, hpk, hkey, hg, hs, hl, hb, hm, -, -⟩, -⟩ :=
    (inv_reachable cfg evs).entries_ok k e he
  have hgate := storeGate_some hg
  refine ⟨k, p, resp, hk, he, hkey ▸ hpk, hs, hgate.2.2.2.2.2.1, hl, hb, hm, ?_,
    layer_hit_eq_miss cfg p resp r e (lookupKey_some hk).1 hg hs⟩
  intro t
  rw [hgate.2.2.2.2.2.2.2.2.2]
  unfold headerTags pageTags
  split
  · rfl
  · rename_i hn
    simp only [List.mem_cons]
    constructor
    · rintro (h | h | h)
      · exact Or.inl h
      · exact Or.inl h
      · exact Or.inr h
    · rintro (h | h)
      · exact Or.inl h
      · exact Or.inr (Or.inr h)

end Trovato.PageCache
