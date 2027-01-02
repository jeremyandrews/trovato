import Trovato.PageCache

/-!
# What the page cache guarantees

The seven properties of the anonymous page cache (B400s), over the model in
`Trovato/PageCache.lean`, for every request, response and run: any list of
lookups, checks, evictions, stores, commits, invalidations and expiries of
any number of requests, interleaved in any order. A lookup answers in two
steps, as the Rust does: the lookup reads the entry and the purge counter,
and the check reads the entry's versions, so a hit is the answer of a check.

1. `never_personal`: a hit only answers a lookup of an anonymous `GET` or
   `HEAD`.
2. `never_ineligible` and `stored_entries_eligible`: only a shareable page,
   within the size cap, of a path and query within their limits, is stored.
3. `key_separation`: requests for different pages get different keys, given
   that SHA 256 has no collision between their two encodings (an explicit
   hypothesis, not an axiom); `key_preimages_differ` proves the encodings
   differ, from `encodeParts_injective`.
4. `freshness` and `freshness_stored_before`: after an invalidation of a tag,
   no check returns an entry whose versions were read before it.
5. `no_race`: a render whose lookup came before an invalidation never stores.
6. `clear_everywhere_misses`: after `clear_everywhere` every page stored
   before it is a miss.
7. `hit_equals_miss`: a hit serves what the store step that made its entry
   was given (`present_hist` finds that step in the run), with the edge
   cache headers the miss that stored it had.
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
    (ts.foldl bumpOne s).purges = s.purges ∧ (ts.foldl bumpOne s).clock = s.clock ∧
    (ts.foldl bumpOne s).reading = s.reading ∧ (ts.foldl bumpOne s).stale = s.stale := by
  induction ts generalizing s with
  | nil => simp
  | cons t ts ih =>
    obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8⟩ := ih (bumpOne s t)
    simp only [List.foldl_cons, h1, h2, h3, h4, h5, h6, h7, h8]
    simp [bumpOne]

@[simp] theorem foldl_entries (ts : List String) (s : State) :
    (ts.foldl bumpOne s).entries = s.entries := (foldl_bumpOne_fields ts s).1
@[simp] theorem foldl_pending (ts : List String) (s : State) :
    (ts.foldl bumpOne s).pending = s.pending := (foldl_bumpOne_fields ts s).2.1
@[simp] theorem foldl_writing (ts : List String) (s : State) :
    (ts.foldl bumpOne s).writing = s.writing := (foldl_bumpOne_fields ts s).2.2.1
@[simp] theorem foldl_epoch (ts : List String) (s : State) :
    (ts.foldl bumpOne s).epoch = s.epoch := (foldl_bumpOne_fields ts s).2.2.2.1
@[simp] theorem foldl_purges (ts : List String) (s : State) :
    (ts.foldl bumpOne s).purges = s.purges := (foldl_bumpOne_fields ts s).2.2.2.2.1
@[simp] theorem foldl_clock (ts : List String) (s : State) :
    (ts.foldl bumpOne s).clock = s.clock := (foldl_bumpOne_fields ts s).2.2.2.2.2.1
@[simp] theorem foldl_reading (ts : List String) (s : State) :
    (ts.foldl bumpOne s).reading = s.reading := (foldl_bumpOne_fields ts s).2.2.2.2.2.2.1
@[simp] theorem foldl_stale (ts : List String) (s : State) :
    (ts.foldl bumpOne s).stale = s.stale := (foldl_bumpOne_fields ts s).2.2.2.2.2.2.2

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

/-- What holds of every pending render. -/
def PendOK (s : State) (p : Pending) : Prop :=
  lookupKey p.req = some p.key ∧ p.head = p.req.head ∧ p.purges ≤ s.purges

/-- What holds of every entry a lookup found and has not checked. -/
def ReadOK (cfg : Config) (s : State) (rd : Reading) : Prop :=
  lookupKey rd.req = some rd.key ∧ rd.purges ≤ s.purges ∧ Good cfg s rd.key rd.entry

/-- The invariant. -/
structure Inv (cfg : Config) (s : State) : Prop where
  lastBump_lt : ∀ t, s.lastBump t < s.clock
  pending_ok : ∀ rid p, s.pending rid = some p → PendOK s p
  reading_ok : ∀ rid rd, s.reading rid = some rd → ReadOK cfg s rd
  entries_ok : ∀ k e, s.entries k = some e → Good cfg s k e
  writing_ok : ∀ rid k e, s.writing rid = some (k, e) → Good cfg s k e

theorem inv_init (cfg : Config) : Inv cfg init where
  lastBump_lt := by intro t; simp [init]
  pending_ok := by intro rid p h; simp [init] at h
  reading_ok := by intro rid rd h; simp [init] at h
  entries_ok := by intro k e h; simp [init] at h
  writing_ok := by intro rid k e h; simp [init] at h

/-- `s'` comes after `s` with no invalidation between: the clock and the purge
counter no smaller, the versions and the ghost stamps the same. -/
def Later (s s' : State) : Prop :=
  s.clock ≤ s'.clock ∧ s.purges ≤ s'.purges ∧ s'.versions = s.versions ∧ s'.lastBump = s.lastBump

theorem good_later {cfg : Config} {s s' : State} {k : Bytes} {e : Entry} (hl : Later s s')
    (h : Good cfg s k e) : Good cfg s' k e := by
  obtain ⟨h1, h2, h3, h4⟩ := h
  obtain ⟨hc, -, hv, hb⟩ := hl
  exact ⟨h1, h2, by omega, by rw [hv, hb]; exact h4⟩

theorem pend_later {s s' : State} {p : Pending} (hl : Later s s') (h : PendOK s p) :
    PendOK s' p := by
  obtain ⟨h1, h2, h3⟩ := h
  exact ⟨h1, h2, by have := hl.2.1; omega⟩

theorem read_later {cfg : Config} {s s' : State} {rd : Reading} (hl : Later s s')
    (h : ReadOK cfg s rd) : ReadOK cfg s' rd := by
  obtain ⟨h1, h2, h3⟩ := h
  exact ⟨h1, by have := hl.2.1; omega, good_later hl h3⟩

theorem upd_some {α β : Type} [DecidableEq α] {f : α → Option β} {a x : α} {b : Option β}
    {v : β} (h : upd f a b x = some v) : (x = a ∧ b = some v) ∨ f x = some v := by
  unfold upd at h
  split at h
  · exact Or.inl ⟨by assumption, h⟩
  · exact Or.inr h

theorem upd_none_some {α β : Type} [DecidableEq α] {f : α → Option β} {a x : α} {v : β}
    (h : upd f a none x = some v) : f x = some v := by
  rcases upd_some h with ⟨-, h⟩ | h
  · simp at h
  · exact h

/-- A step with no invalidation keeps the invariant when every value it
adds to a map holds what the invariant asks of it. -/
theorem inv_of_later {cfg : Config} {s s' : State} (h : Inv cfg s) (hl : Later s s')
    (hp : ∀ rid p, s'.pending rid = some p → s.pending rid = some p ∨ PendOK s' p)
    (hr : ∀ rid rd, s'.reading rid = some rd → s.reading rid = some rd ∨ ReadOK cfg s' rd)
    (he : ∀ k e, s'.entries k = some e → s.entries k = some e ∨ Good cfg s' k e)
    (hw : ∀ rid k e, s'.writing rid = some (k, e) →
      s.writing rid = some (k, e) ∨ Good cfg s' k e) :
    Inv cfg s' where
  lastBump_lt := by
    intro t; rw [hl.2.2.2]; have := h.lastBump_lt t; have := hl.1; omega
  pending_ok := by
    intro rid p hp'
    rcases hp rid p hp' with h' | h'
    · exact pend_later hl (h.pending_ok rid p h')
    · exact h'
  reading_ok := by
    intro rid rd hr'
    rcases hr rid rd hr' with h' | h'
    · exact read_later hl (h.reading_ok rid rd h')
    · exact h'
  entries_ok := by
    intro k e he'
    rcases he k e he' with h' | h'
    · exact good_later hl (h.entries_ok k e h')
    · exact h'
  writing_ok := by
    intro rid k e hw'
    rcases hw rid k e hw' with h' | h'
    · exact good_later hl (h.writing_ok rid k e h')
    · exact h'

theorem later_tick {s s' : State} (hc : s'.clock = s.clock) (hp : s.purges ≤ s'.purges)
    (hv : s'.versions = s.versions) (hb : s'.lastBump = s.lastBump) : Later s (tick s') :=
  ⟨by simp [tick]; omega, by simpa [tick] using hp, by simpa [tick] using hv,
    by simpa [tick] using hb⟩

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
    · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
        (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr)
        (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
    · rename_i k hk
      have hnew : ∀ rid' p, (tick (beginRender s rid k r s.purges)).pending rid' = some p →
          s.pending rid' = some p ∨ PendOK (tick (beginRender s rid k r s.purges)) p := by
        intro rid' p hp
        try simp only [tick, beginRender] at hp
        rcases upd_some hp with ⟨-, hsome⟩ | hp
        · simp only [Option.some.injEq] at hsome; subst hsome
          exact Or.inr ⟨hk, rfl, by simp [tick, beginRender]⟩
        · exact Or.inl hp
      split
      · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl) hnew
          (fun _ _ hr => Or.inl hr) (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
      · rename_i e he
        split
        · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl) hnew
            (fun _ _ hr => Or.inl hr) (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
        · have hl : Later s (tick { s with reading := upd s.reading rid (some ⟨k, e, s.purges, r⟩) }) :=
            later_tick rfl (Nat.le_refl _) rfl rfl
          refine inv_of_later h hl (fun _ _ hp => Or.inl hp) ?_
            (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
          intro rid' rd hr
          try simp only [tick] at hr
          rcases upd_some hr with ⟨-, hsome⟩ | hr
          · simp only [Option.some.injEq] at hsome; subst hsome
            exact Or.inr ⟨hk, by simp [tick], good_later hl (h.entries_ok k e he)⟩
          · exact Or.inl hr
  | check rid =>
    simp only [step]
    split
    · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
        (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr)
        (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
    · rename_i rd hrd
      have hreads : ∀ (s' : State), s'.reading = upd s.reading rid none →
          ∀ rid' rd', s'.reading rid' = some rd' → s.reading rid' = some rd' := by
        intro s' hs' rid' rd' h'
        rw [hs'] at h'
        exact upd_none_some h'
      split
      · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
          (fun _ _ hp => Or.inl hp) (fun rid' rd' hr => Or.inl (hreads _ rfl rid' rd' hr))
          (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
      · obtain ⟨hk, hpu, -⟩ := h.reading_ok rid rd hrd
        refine inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl) ?_
          (fun rid' rd' hr => Or.inl (hreads _ rfl rid' rd' hr))
          (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
        intro rid' p hp
        try simp only [tick, beginRender] at hp
        rcases upd_some hp with ⟨-, hsome⟩ | hp
        · simp only [Option.some.injEq] at hsome; subst hsome
          exact Or.inr ⟨hk, rfl, by simp [tick, beginRender]; omega⟩
        · exact Or.inl hp
  | evict rid =>
    simp only [step]
    split
    · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
        (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr)
        (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
    · split
      · split
        · refine inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
            (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr) ?_
            (fun _ _ _ hw => Or.inl hw)
          intro k' e' he
          try simp only [tick] at he
          exact Or.inl (upd_none_some he)
        · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
            (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr)
            (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
      · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
          (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr)
          (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
  | store rid resp ep =>
    simp only [step]
    split
    · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
        (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr)
        (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
    · rename_i p hp
      have hpend : ∀ (s' : State), s'.pending = upd s.pending rid none →
          ∀ rid' p', s'.pending rid' = some p' → s.pending rid' = some p' := by
        intro s' hs' rid' p' h'
        rw [hs'] at h'
        exact upd_none_some h'
      split
      · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
          (fun rid' p' hp' => Or.inl (hpend _ rfl rid' p' hp')) (fun _ _ hr => Or.inl hr)
          (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
      · rename_i ct tags hg
        split
        · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
            (fun rid' p' hp' => Or.inl (hpend _ rfl rid' p' hp')) (fun _ _ hr => Or.inl hr)
            (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
        · rename_i hsize
          simp only [not_or, Nat.not_lt] at hsize
          split
          · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
              (fun rid' p' hp' => Or.inl (hpend _ rfl rid' p' hp')) (fun _ _ hr => Or.inl hr)
              (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
          · refine inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
              (fun rid' p' hp' => Or.inl (hpend _ rfl rid' p' hp')) (fun _ _ hr => Or.inl hr)
              (fun _ _ he => Or.inl he) ?_
            intro rid' k' e' hw
            try simp only [tick] at hw
            rcases upd_some hw with ⟨-, hsome⟩ | hw
            · simp only [Option.some.injEq, Prod.mk.injEq] at hsome
              obtain ⟨rfl, rfl⟩ := hsome
              obtain ⟨hk, -, -⟩ := h.pending_ok rid p hp
              have htags := storeGate_tags hg
              refine Or.inr ⟨⟨p, resp, hk, rfl, hg, rfl, rfl, rfl, rfl, by omega,
                by dsimp only; omega⟩, ?_, ?_, ?_⟩
              · rw [htags]; exact pageTags_site _
              · simp [tick]
              · intro t v hm
                have := mem_zip_map hm
                exact ⟨by simp [this, tick], fun _ => by simpa [tick] using h.lastBump_lt t⟩
            · exact Or.inl hw
  | commit rid =>
    simp only [step]
    split
    · exact inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
        (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr)
        (fun _ _ he => Or.inl he) (fun _ _ _ hw => Or.inl hw)
    · rename_i k e hw
      have hl : Later s (tick { s with entries := upd s.entries k (some e), writing := upd s.writing rid none }) :=
        later_tick rfl (Nat.le_refl _) rfl rfl
      refine inv_of_later h hl (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr) ?_ ?_
      · intro k' e' he
        try simp only [tick] at he
        rcases upd_some he with ⟨rfl, hsome⟩ | he
        · cases hsome
          exact Or.inr (good_later hl (h.writing_ok rid _ _ hw))
        · exact Or.inl he
      · intro rid' k' e' hw'
        try simp only [tick] at hw'
        exact Or.inl (upd_none_some hw')
  | invalidate tags all =>
    simp only [step]
    have goodF : ∀ k e, Good cfg s k e →
        Good cfg (tick { (bumped tags all).foldl bumpOne s with purges := s.purges + 1 }) k e := by
      intro k e ⟨h1, h2, h3, h4⟩
      exact ⟨h1, h2, by simp [tick]; omega, foldl_bumpOne_VI _ s e h4⟩
    refine ⟨?_, ?_, ?_, ?_, ?_⟩
    · intro t
      have := h.lastBump_lt t
      simp only [tick, foldl_clock]
      rcases foldl_bumpOne_lastBump (bumped tags all) s t with ⟨h', -⟩ | ⟨h', -⟩ <;>
        rw [h'] <;> omega
    · intro rid p hp
      simp only [tick, foldl_pending] at hp
      obtain ⟨a, b, c⟩ := h.pending_ok rid p hp
      exact ⟨a, b, by simp [tick]; omega⟩
    · intro rid rd hr
      simp only [tick, foldl_reading] at hr
      obtain ⟨a, b, c⟩ := h.reading_ok rid rd hr
      exact ⟨a, by simp [tick]; omega, goodF _ _ c⟩
    · intro k e he
      simp only [tick, foldl_entries] at he
      exact goodF k e (h.entries_ok k e he)
    · intro rid k e he
      simp only [tick, foldl_writing] at he
      exact goodF k e (h.writing_ok rid k e he)
  | expire k =>
    simp only [step]
    refine inv_of_later h (later_tick rfl (Nat.le_refl _) rfl rfl)
      (fun _ _ hp => Or.inl hp) (fun _ _ hr => Or.inl hr) ?_ (fun _ _ _ hw => Or.inl hw)
    intro k' e' he
    try simp only [tick] at he
    exact Or.inl (upd_none_some he)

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

theorem exec_snoc (cfg : Config) (s : State) (a : List Event) (ev : Event) :
    exec cfg s (a ++ [ev]) = (step cfg (exec cfg s a) ev).1 := by
  rw [exec_append]; rfl

/-! ## Monotone counters -/

theorem clock_step (cfg : Config) (s : State) (ev : Event) :
    (step cfg s ev).1.clock = s.clock + 1 := by
  cases ev <;> simp only [step] <;> (repeat' split) <;> simp [tick, beginRender]

theorem purges_step (cfg : Config) (s : State) (ev : Event) :
    s.purges ≤ (step cfg s ev).1.purges := by
  cases ev <;> simp only [step] <;> (repeat' split) <;> simp [tick, beginRender]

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
  | invalidate tags all =>
    simp only [step, tick]
    have := h.lastBump_lt t
    rcases foldl_bumpOne_lastBump (bumped tags all) s t with ⟨h', -⟩ | ⟨h', -⟩ <;>
      rw [h'] <;> omega
  | _ => simp only [step] <;> (repeat' split) <;> simp [tick, beginRender]

theorem lastBump_exec (cfg : Config) (s : State) (evs : List Event) (h : Inv cfg s)
    (t : String) : s.lastBump t ≤ (exec cfg s evs).lastBump t := by
  induction evs generalizing s with
  | nil => exact Nat.le_refl _
  | cons ev evs ih =>
    exact Nat.le_trans (lastBump_step cfg s ev h t) (ih _ (inv_step cfg s ev h))

/-! ## Where a value came from -/

/-- A found entry was found by a lookup of that request, with its request. -/
theorem reading_step (cfg : Config) (s : State) (ev : Event) (rid : Nat) (rd : Reading)
    (h : (step cfg s ev).1.reading rid = some rd) :
    s.reading rid = some rd ∨ ev = .lookup rid rd.req := by
  cases ev with
  | lookup rid' r =>
    simp only [step] at h
    split at h
    · exact Or.inl h
    · split at h
      · exact Or.inl h
      · split at h
        · exact Or.inl h
        · rcases upd_some h with ⟨rfl, hsome⟩ | h
          · simp only [Option.some.injEq] at hsome; subst hsome; exact Or.inr rfl
          · exact Or.inl h
  | check rid' =>
    simp only [step] at h
    split at h
    · exact Or.inl h
    · split at h
      · exact Or.inl (upd_none_some h)
      · exact Or.inl (upd_none_some h)
  | evict rid' =>
    simp only [step] at h
    split at h
    · exact Or.inl h
    · split at h
      · split at h
        · exact Or.inl h
        · exact Or.inl h
      · exact Or.inl h
  | store rid' resp ep =>
    simp only [step] at h
    split at h
    · exact Or.inl h
    · split at h
      · exact Or.inl h
      · split at h
        · exact Or.inl h
        · split at h
          · exact Or.inl h
          · exact Or.inl h
  | commit rid' =>
    simp only [step] at h
    split at h
    · exact Or.inl h
    · exact Or.inl h
  | invalidate tags all =>
    simp only [step, tick, foldl_reading] at h
    exact Or.inl h
  | expire k => exact Or.inl h

theorem reading_hist_from (cfg : Config) (evs : List Event) : ∀ (s : State) (rid : Nat)
    (rd : Reading), (exec cfg s evs).reading rid = some rd →
    s.reading rid = some rd ∨ ∃ a b, evs = a ++ .lookup rid rd.req :: b := by
  induction evs with
  | nil => intro s rid rd h; exact Or.inl h
  | cons ev evs ih =>
    intro s rid rd h
    rcases ih _ rid rd h with h | ⟨a, b, rfl⟩
    · rcases reading_step cfg s ev rid rd h with h | h
      · exact Or.inl h
      · subst h; exact Or.inr ⟨[], evs, rfl⟩
    · exact Or.inr ⟨ev :: a, b, rfl⟩

theorem reading_hist (cfg : Config) (evs : List Event) (rid : Nat) (rd : Reading)
    (h : (exec cfg init evs).reading rid = some rd) :
    ∃ a b, evs = a ++ .lookup rid rd.req :: b := by
  rcases reading_hist_from cfg evs init rid rd h with h | h
  · simp [init] at h
  · exact h

/-- An entry is in the cache, decided and not yet written, or found by a
lookup and not yet checked. -/
def Present (s : State) (k : Bytes) (e : Entry) : Prop :=
  s.entries k = some e ∨ (∃ rid, s.writing rid = some (k, e)) ∨
    (∃ rid rd, s.reading rid = some rd ∧ rd.key = k ∧ rd.entry = e)

/-- The store step of request `rid` for response `resp`, run on `s`, stored
`e` under `k`: it answered `stored true`, and `e` holds the status, content
type, language, body and map of `resp`. -/
def MadeBy (cfg : Config) (s : State) (k : Bytes) (e : Entry) (rid : Nat) (resp : Response)
    (ep : String) : Prop :=
  ∃ p, s.pending rid = some p ∧ p.key = k ∧ (step cfg s (.store rid resp ep)).2 = .stored true ∧
    storeGate cfg p resp = some (e.content_type, e.tags) ∧ e.status = resp.status ∧
    e.content_language = resp.content_language ∧ e.body = resp.body ∧ e.map = resp.map

theorem present_step (cfg : Config) (s : State) (ev : Event) (k : Bytes) (e : Entry)
    (h : Present (step cfg s ev).1 k e) :
    Present s k e ∨ ∃ rid resp ep, ev = .store rid resp ep ∧ MadeBy cfg s k e rid resp ep := by
  rcases h with he | ⟨rid, hw⟩ | ⟨rid, rd, hr, hk, hre⟩
  · -- An entry: committed from a write, or there before.
    cases ev with
    | commit rid' =>
      simp only [step] at he
      split at he
      · exact Or.inl (Or.inl he)
      · rename_i k₀ e₀ hw₀
        rcases upd_some he with ⟨rfl, hsome⟩ | he
        · cases hsome; exact Or.inl (Or.inr (Or.inl ⟨rid', hw₀⟩))
        · exact Or.inl (Or.inl he)
    | evict rid' =>
      simp only [step] at he
      split at he
      · exact Or.inl (Or.inl he)
      · split at he
        · split at he
          · exact Or.inl (Or.inl (upd_none_some he))
          · exact Or.inl (Or.inl he)
        · exact Or.inl (Or.inl he)
    | expire k' => exact Or.inl (Or.inl (upd_none_some he))
    | invalidate tags all =>
      simp only [step, tick, foldl_entries] at he
      exact Or.inl (Or.inl he)
    | lookup rid' r =>
      simp only [step] at he
      split at he
      · exact Or.inl (Or.inl he)
      · split at he
        · exact Or.inl (Or.inl he)
        · split at he
          · exact Or.inl (Or.inl he)
          · exact Or.inl (Or.inl he)
    | check rid' =>
      simp only [step] at he
      split at he
      · exact Or.inl (Or.inl he)
      · split at he
        · exact Or.inl (Or.inl he)
        · exact Or.inl (Or.inl he)
    | store rid' resp ep =>
      simp only [step] at he
      split at he
      · exact Or.inl (Or.inl he)
      · split at he
        · exact Or.inl (Or.inl he)
        · split at he
          · exact Or.inl (Or.inl he)
          · split at he
            · exact Or.inl (Or.inl he)
            · exact Or.inl (Or.inl he)
  · -- A write: decided by this store, or there before.
    cases ev with
    | store rid' resp ep =>
      have hstep := hw
      simp only [step] at hw
      split at hw
      · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
      · rename_i p hp
        split at hw
        · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
        · rename_i ct tags hg
          split at hw
          · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
          · rename_i hsize
            split at hw
            · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
            · rename_i hpur
              rcases upd_some hw with ⟨rfl, hsome⟩ | hw
              · simp only [Option.some.injEq, Prod.mk.injEq] at hsome
                obtain ⟨rfl, rfl⟩ := hsome
                refine Or.inr ⟨rid, resp, ep, rfl, p, hp, rfl, ?_, hg, rfl, rfl, rfl, rfl⟩
                simp only [step, hp, hg]
                simp only [hsize, hpur, ↓reduceIte]
              · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
    | commit rid' =>
      simp only [step] at hw
      split at hw
      · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
      · exact Or.inl (Or.inr (Or.inl ⟨rid, upd_none_some hw⟩))
    | invalidate tags all =>
      simp only [step, tick, foldl_writing] at hw
      exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
    | expire k' => exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
    | lookup rid' r =>
      simp only [step] at hw
      split at hw
      · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
      · split at hw
        · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
        · split at hw
          · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
          · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
    | check rid' =>
      simp only [step] at hw
      split at hw
      · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
      · split at hw
        · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
        · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
    | evict rid' =>
      simp only [step] at hw
      split at hw
      · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
      · split at hw
        · split at hw
          · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
          · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
        · exact Or.inl (Or.inr (Or.inl ⟨rid, hw⟩))
  · -- A found entry: in the cache when the lookup read it, or found before.
    subst hk hre
    rcases reading_step cfg s ev rid rd hr with hr' | hev
    · exact Or.inl (Or.inr (Or.inr ⟨rid, rd, hr', rfl, rfl⟩))
    · subst hev
      simp only [step] at hr
      split at hr
      · exact Or.inl (Or.inr (Or.inr ⟨rid, rd, hr, rfl, rfl⟩))
      · rename_i k₀ hk₀
        split at hr
        · exact Or.inl (Or.inr (Or.inr ⟨rid, rd, hr, rfl, rfl⟩))
        · rename_i e₀ he₀
          split at hr
          · exact Or.inl (Or.inr (Or.inr ⟨rid, rd, hr, rfl, rfl⟩))
          · rcases upd_some hr with ⟨-, hsome⟩ | hr
            · rw [← Option.some.inj hsome]; exact Or.inl (Or.inl he₀)
            · exact Or.inl (Or.inr (Or.inr ⟨rid, rd, hr, rfl, rfl⟩))

/-- Where an entry present after a run from `s` came from. -/
theorem present_hist_from (cfg : Config) (evs : List Event) : ∀ (s : State) (k : Bytes)
    (e : Entry), Present (exec cfg s evs) k e →
    Present s k e ∨ ∃ a b rid resp ep, evs = a ++ .store rid resp ep :: b ∧
      MadeBy cfg (exec cfg s a) k e rid resp ep := by
  induction evs with
  | nil => intro s k e h; exact Or.inl h
  | cons ev evs ih =>
    intro s k e h
    rcases ih _ k e h with h | ⟨a, b, rid, resp, ep, rfl, hm⟩
    · rcases present_step cfg s ev k e h with h | ⟨rid, resp, ep, rfl, hm⟩
      · exact Or.inl h
      · exact Or.inr ⟨[], evs, rid, resp, ep, rfl, hm⟩
    · exact Or.inr ⟨ev :: a, b, rid, resp, ep, rfl, hm⟩

/-- Every entry in the cache, being written, or found was made by a store
step of the run, which answered `stored true` for a response whose status,
content type, language, body and map it holds. -/
theorem present_hist (cfg : Config) (evs : List Event) (k : Bytes) (e : Entry)
    (h : Present (exec cfg init evs) k e) :
    ∃ a b rid resp ep, evs = a ++ .store rid resp ep :: b ∧
      MadeBy cfg (exec cfg init a) k e rid resp ep := by
  rcases present_hist_from cfg evs init k e h with h | h
  · rcases h with h | ⟨_, h⟩ | ⟨_, _, h, -⟩ <;> simp [init] at h
  · exact h

theorem present_stamp (cfg : Config) (evs : List Event) (k : Bytes) (e : Entry)
    (h : Present (exec cfg init evs) k e) : e.stamp < (exec cfg init evs).clock := by
  have hinv := inv_reachable cfg evs
  rcases h with h | ⟨rid, h⟩ | ⟨rid, rd, h, rfl, rfl⟩
  · exact (hinv.entries_ok _ _ h).2.2.1
  · exact (hinv.writing_ok _ _ _ h).2.2.1
  · exact (hinv.reading_ok _ _ h).2.2.2.2.1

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

/-- A check that hits served the entry its lookup found, and found it fresh. -/
theorem hit_entry {cfg : Config} {s : State} {rid : Nat} {e : Entry}
    (h : (step cfg s (.check rid)).2 = .hit e) :
    ∃ rd, s.reading rid = some rd ∧ rd.entry = e ∧ fresh s e = true := by
  simp only [step] at h
  split at h
  · simp at h
  · rename_i rd hrd
    split at h
    · rename_i hf
      simp only [Output.hit.injEq] at h
      subst h
      exact ⟨rd, hrd, rfl, hf⟩
    · simp at h

/-! ## 1. Never personal -/

/-- Lookup returns a stored entry only for a `GET` or `HEAD` request with no session cookie and no `Authorization`. -/
theorem never_personal (cfg : Config) (evs : List Event) (rid : Nat) (e : Entry)
    (h : (step cfg (exec cfg init evs) (.check rid)).2 = .hit e) :
    ∃ a b r, evs = a ++ .lookup rid r :: b ∧
      r.get_or_head = true ∧ r.has_session_cookie = false ∧ r.has_authorization = false := by
  obtain ⟨rd, hrd, -, -⟩ := hit_entry h
  obtain ⟨hk, -, -⟩ := (inv_reachable cfg evs).reading_ok rid rd hrd
  obtain ⟨a, b, hab⟩ := reading_hist cfg evs rid rd hrd
  have := (lookupKey_some hk).1
  simp only [requestMayBeShared, Bool.and_eq_true, Bool.not_eq_true'] at this
  exact ⟨a, b, rd.req, hab, this.1.1, this.1.2, this.2⟩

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

/-- The pre hash encodings of two requests that differ in tenant, resolved
scheme, host (ignoring case), path or raw query are different. -/
theorem key_preimages_differ (r₁ r₂ : Request) (k₁ k₂ host₁ host₂ : Bytes)
    (hk₁ : lookupKey r₁ = some k₁) (hk₂ : lookupKey r₂ = some k₂)
    (hh₁ : r₁.host = some host₁) (hh₂ : r₂.host = some host₂)
    (bounded : r₁.tenant.length < 2^64 ∧ r₂.tenant.length < 2^64 ∧
      host₁.length < 2^64 ∧ host₂.length < 2^64)
    (differ : r₁.tenant ≠ r₂.tenant ∨ r₁.https ≠ r₂.https ∨
      lowerBytes host₁ ≠ lowerBytes host₂ ∨ keyPath r₁ ≠ keyPath r₂ ∨ r₁.query ≠ r₂.query) :
    k₁ ≠ k₂ := by
  intro hkk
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

/-- Two requests that differ in tenant, resolved scheme, host (ignoring case), path or raw query get different keys, assuming SHA 256 has no collision between their two encodings. -/
theorem key_separation {α : Type} (sha256 : Bytes → α)
    (r₁ r₂ : Request) (k₁ k₂ host₁ host₂ : Bytes)
    (hk₁ : lookupKey r₁ = some k₁) (hk₂ : lookupKey r₂ = some k₂)
    (no_collision : sha256 k₁ = sha256 k₂ → k₁ = k₂)
    (hh₁ : r₁.host = some host₁) (hh₂ : r₂.host = some host₂)
    (bounded : r₁.tenant.length < 2^64 ∧ r₂.tenant.length < 2^64 ∧
      host₁.length < 2^64 ∧ host₂.length < 2^64)
    (differ : r₁.tenant ≠ r₂.tenant ∨ r₁.https ≠ r₂.https ∨
      lowerBytes host₁ ≠ lowerBytes host₂ ∨ keyPath r₁ ≠ keyPath r₂ ∨ r₁.query ≠ r₂.query) :
    sha256 k₁ ≠ sha256 k₂ := fun heq =>
  key_preimages_differ r₁ r₂ k₁ k₂ host₁ host₂ hk₁ hk₂ hh₁ hh₂ bounded differ (no_collision heq)

/-! ## 4. Freshness -/

theorem foldl_bumpOne_lastBump_mem (ts : List String) (s : State) (t : String) (h : t ∈ ts) :
    (ts.foldl bumpOne s).lastBump t = s.clock := by
  rcases foldl_bumpOne_lastBump ts s t with ⟨-, hn⟩ | ⟨h', -⟩
  · exact absurd h hn
  · exact h'

/-- Once an invalidation of tag `t` has completed, no later lookup returns an entry carrying `t` whose versions were read before it. -/
theorem freshness (cfg : Config) (evs₁ evs₂ : List Event) (tags : List String) (all : Bool)
    (t : String) (ht : t ∈ bumped tags all) (rid : Nat) (e : Entry)
    (h : (step cfg (exec cfg init (evs₁ ++ [.invalidate tags all] ++ evs₂)) (.check rid)).2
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
  obtain ⟨rd, hrd, hre, hf⟩ := hit_entry h
  obtain ⟨-, -, -, -, -, hvi⟩ := hinv₃.reading_ok rid rd hrd
  rw [hre] at hvi
  simp only [fresh, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq, List.all_eq_true] at hf
  obtain ⟨⟨⟨⟨-, hlen⟩, -⟩, -⟩, hall⟩ := hf
  obtain ⟨v, hv⟩ := mem_zip_of_mem hlen hte
  have heq : s₃.versions t = v := by simpa using hall _ hv
  have := (hvi t v hv).2 heq.symm
  show s₁.clock < e.stamp
  omega

/-- Once an invalidation of tag `t` has completed, no later lookup returns an entry stored, decided, or found before it that carries `t`. -/
theorem freshness_stored_before (cfg : Config) (evs₁ evs₂ : List Event) (tags : List String)
    (all : Bool) (t : String) (ht : t ∈ bumped tags all) (rid : Nat) (e e₀ : Entry) (k : Bytes)
    (before : Present (exec cfg init evs₁) k e₀)
    (h : (step cfg (exec cfg init (evs₁ ++ [.invalidate tags all] ++ evs₂)) (.check rid)).2
      = .hit e)
    (hte : t ∈ e.tags) : e ≠ e₀ := by
  have hlt := freshness cfg evs₁ evs₂ tags all t ht rid e h hte
  have hst := present_stamp cfg evs₁ k e₀ before
  intro heq
  subst heq
  omega

/-! ## 5. No race -/

/-- What a request's render and found entry hold of the purge counter. -/
def PurgesAtMost (s : State) (rid P : Nat) : Prop :=
  (∀ p, s.pending rid = some p → p.purges ≤ P) ∧ (∀ rd, s.reading rid = some rd → rd.purges ≤ P)

theorem purgesAtMost_step (cfg : Config) (s : State) (ev : Event) (rid P : Nat)
    (h : PurgesAtMost s rid P) (hev : ∀ r, ev ≠ .lookup rid r) :
    PurgesAtMost (step cfg s ev).1 rid P := by
  obtain ⟨hp, hr⟩ := h
  have keep : ∀ s' : State, s'.pending rid = s.pending rid → s'.reading rid = s.reading rid →
      PurgesAtMost s' rid P := by
    intro s' h1 h2
    exact ⟨fun p h => hp p (h1 ▸ h), fun rd h => hr rd (h2 ▸ h)⟩
  cases ev with
  | lookup rid' r =>
    have hne : rid ≠ rid' := fun he => hev r (by rw [he])
    simp only [step]
    split
    · exact keep _ rfl rfl
    · split
      · exact keep _ (by simp [tick, beginRender, upd_other _ _ hne]) rfl
      · split
        · exact keep _ (by simp [tick, beginRender, upd_other _ _ hne]) rfl
        · exact keep _ rfl (by simp [tick, upd_other _ _ hne])
  | check rid' =>
    simp only [step]
    split
    · exact keep _ rfl rfl
    · rename_i rd hrd
      by_cases hne : rid = rid'
      · subst hne
        split
        · exact ⟨fun p h => hp p h, fun rd' h => by simp [tick] at h⟩
        · refine ⟨fun p h => ?_, fun rd' h => by simp [tick, beginRender] at h⟩
          simp only [tick, beginRender, upd_same, Option.some.injEq] at h
          subst h
          exact hr rd hrd
      · split
        · exact keep _ rfl (by simp [tick, upd_other _ _ hne])
        · exact keep _ (by simp [tick, beginRender, upd_other _ _ hne])
            (by simp [tick, beginRender, upd_other _ _ hne])
  | evict rid' =>
    simp only [step]
    split
    · exact keep _ rfl rfl
    · split
      · split
        · exact keep _ rfl rfl
        · exact keep _ rfl rfl
      · exact keep _ rfl rfl
  | store rid' resp ep =>
    have hpend : ∀ s' : State, s'.pending = upd s.pending rid' none →
        s'.reading = s.reading → PurgesAtMost s' rid P := by
      intro s' h1 h2
      refine ⟨fun p h => ?_, fun rd h => hr rd (h2 ▸ h)⟩
      rw [h1] at h
      exact hp p (upd_none_some h)
    simp only [step]
    split
    · exact keep _ rfl rfl
    · split
      · exact hpend _ rfl rfl
      · split
        · exact hpend _ rfl rfl
        · split
          · exact hpend _ rfl rfl
          · exact hpend _ rfl rfl
  | commit rid' =>
    simp only [step]
    split
    · exact keep _ rfl rfl
    · exact keep _ rfl rfl
  | invalidate tags all => exact keep _ (by simp [step, tick]) (by simp [step, tick])
  | expire k => exact keep _ rfl rfl

theorem purgesAtMost_exec (cfg : Config) (s : State) (evs : List Event) (rid P : Nat)
    (h : PurgesAtMost s rid P) (hev : ∀ ev ∈ evs, ∀ r, ev ≠ .lookup rid r) :
    PurgesAtMost (exec cfg s evs) rid P := by
  induction evs generalizing s with
  | nil => exact h
  | cons ev evs ih =>
    exact ih _ (purgesAtMost_step cfg s ev rid P h (hev ev (by simp)))
      (fun e he => hev e (by simp [he]))

/-- A store never succeeds when a purge happened since its render began. -/
theorem store_refused_after_purge (cfg : Config) (s : State) (rid : Nat) (p : Pending)
    (resp : Response) (ep : String) (hp : s.pending rid = some p) (hne : s.purges ≠ p.purges) :
    (step cfg s (.store rid resp ep)).2 = .stored false := by
  simp only [step, hp]
  split
  · rfl
  · split
    · rfl
    · simp_all

/-- For any interleaving, a render that began before an invalidation which completes before its store never stores. -/
theorem no_race (cfg : Config) (evs₁ evs₂ evs₃ : List Event) (rid : Nat) (r : Request)
    (resp : Response) (ep : String) (tags : List String) (all : Bool)
    (hother : ∀ ev ∈ evs₂ ++ evs₃, ∀ r', ev ≠ .lookup rid r') :
    (step cfg (exec cfg init (evs₁ ++ [.lookup rid r] ++ evs₂ ++ [.invalidate tags all] ++ evs₃))
      (.store rid resp ep)).2 = .stored false := by
  let s₀ := exec cfg init evs₁
  let P := s₀.purges
  have hinv₀ : Inv cfg s₀ := inv_reachable cfg evs₁
  -- The lookup left every render and found entry of the request at the
  -- counter it read, or older.
  have h₁ : PurgesAtMost (step cfg s₀ (.lookup rid r)).1 rid P := by
    have hp := hinv₀.pending_ok rid
    have hr := hinv₀.reading_ok rid
    simp only [step]
    split
    · exact ⟨fun p h => (hp p h).2.2, fun rd h => (hr rd h).2.1⟩
    · split
      · refine ⟨fun p h => ?_, fun rd h => (hr rd h).2.1⟩
        simp only [tick, beginRender, upd_same, Option.some.injEq] at h
        subst h; exact Nat.le_refl _
      · split
        · refine ⟨fun p h => ?_, fun rd h => (hr rd h).2.1⟩
          simp only [tick, beginRender, upd_same, Option.some.injEq] at h
          subst h; exact Nat.le_refl _
        · refine ⟨fun p h => (hp p h).2.2, fun rd h => ?_⟩
          simp only [tick, upd_same, Option.some.injEq] at h
          subst h; exact Nat.le_refl _
  have hl : evs₁ ++ [.lookup rid r] ++ evs₂ ++ [.invalidate tags all] ++ evs₃ =
      evs₁ ++ ([.lookup rid r] ++ (evs₂ ++ [.invalidate tags all] ++ evs₃)) := by simp
  rw [hl, exec_append, exec_append]
  have e1 : exec cfg (exec cfg init evs₁) [.lookup rid r] = (step cfg s₀ (.lookup rid r)).1 := rfl
  rw [e1]
  have hrest : ∀ ev ∈ evs₂ ++ [.invalidate tags all] ++ evs₃, ∀ r', ev ≠ .lookup rid r' := by
    intro ev hev r' heq
    subst heq
    simp only [List.mem_append, List.mem_singleton] at hev
    rcases hev with (h | h) | h
    · exact hother _ (by simp [h]) r' rfl
    · cases h
    · exact hother _ (by simp [h]) r' rfl
  have h₂ := purgesAtMost_exec cfg _ _ rid P h₁ hrest
  have hgt : P < (exec cfg (step cfg s₀ (.lookup rid r)).1
      (evs₂ ++ [.invalidate tags all] ++ evs₃)).purges :=
    Nat.lt_of_le_of_lt (purges_step cfg s₀ (.lookup rid r))
      (purges_exec_invalidate cfg _ (evs₂ ++ [.invalidate tags all] ++ evs₃) tags all (by simp))
  generalize exec cfg (step cfg s₀ (.lookup rid r)).1 (evs₂ ++ [.invalidate tags all] ++ evs₃)
    = S at h₂ hgt ⊢
  cases hp : S.pending rid with
  | none => simp [step, hp]
  | some p =>
    exact store_refused_after_purge cfg S rid p resp ep hp (by have := h₂.1 p hp; omega)

/-! ## 6. Clear everything -/

/-- After `clear_everywhere`, every entry stored before it is a miss: a later hit is always of an entry whose versions were read after it began. -/
theorem clear_everywhere_misses (cfg : Config) (evs₁ between evs₂ : List Event) (rid : Nat)
    (e : Entry)
    (h : (step cfg (exec cfg init (evs₁ ++ clearEverywhere between ++ evs₂)) (.check rid)).2
      = .hit e) :
    (exec cfg init evs₁).clock < e.stamp := by
  have hl : evs₁ ++ clearEverywhere between ++ evs₂ =
      evs₁ ++ [.invalidate [] true] ++ (between ++ [.invalidate [] true] ++ evs₂) := by
    simp [clearEverywhere]
  rw [hl] at h
  have hinv := inv_reachable cfg (evs₁ ++ [.invalidate [] true] ++
    (between ++ [.invalidate [] true] ++ evs₂))
  obtain ⟨rd, hrd, hre, -⟩ := hit_entry h
  have hsite := (hinv.reading_ok rid rd hrd).2.2.2.1
  rw [hre] at hsite
  exact freshness cfg evs₁ _ [] true SITE (by simp [bumped]) rid e h hsite

/-- After `clear_everywhere`, no entry stored, being stored, or found before it is ever served again. -/
theorem clear_everywhere_stored_before (cfg : Config) (evs₁ between evs₂ : List Event)
    (rid : Nat) (e e₀ : Entry) (k : Bytes) (before : Present (exec cfg init evs₁) k e₀)
    (h : (step cfg (exec cfg init (evs₁ ++ clearEverywhere between ++ evs₂)) (.check rid)).2
      = .hit e) : e ≠ e₀ := by
  have hlt := clear_everywhere_misses cfg evs₁ between evs₂ rid e h
  have hst := present_stamp cfg evs₁ k e₀ before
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
    obtain ⟨⟨⟨h1, h2⟩, h3⟩, ⟨⟨⟨⟨h4, h5⟩, h6⟩, h7⟩, h8⟩⟩ := hsh
    simp [h1, h2, h3, h6, h7, h8, hr.1.1, hr.1.2, hr.2]
  unfold EdgeCache.layer
  rw [hdi, hitInput_prepare, hcc, hv]
  rfl

/-- A hit serves the status, content type, language and body of the response whose store made its entry (no body for a `HEAD`, as on a miss), and records tags naming the same tag header, so the edge cache emits the same headers as on the miss that stored it. -/
theorem hit_equals_miss (cfg : Config) (evs : List Event) (rid : Nat) (e : Entry)
    (h : (step cfg (exec cfg init evs) (.check rid)).2 = .hit e) :
    ∃ (rd : Reading), (exec cfg init evs).reading rid = some rd ∧ rd.entry = e ∧
      (∃ a b, evs = a ++ .lookup rid rd.req :: b) ∧
      ∃ (a b : List Event) (rid' : Nat) (resp : Response) (ep : String) (p : Pending),
        evs = a ++ .store rid' resp ep :: b ∧
        (exec cfg init a).pending rid' = some p ∧ p.key = rd.key ∧
        (step cfg (exec cfg init a) (.store rid' resp ep)).2 = .stored true ∧
        hitServed rd.req.head e = { missServed rd.req.head resp with recorded := e.tags } ∧
        (∀ t, headerTags e.tags t ↔ headerTags resp.tags t) ∧
        EdgeCache.layer (edgeInput cfg p.req resp) = EdgeCache.layer (hitInput cfg rd.req e) := by
  obtain ⟨rd, hrd, hre, -⟩ := hit_entry h
  obtain ⟨hk, -, -⟩ := (inv_reachable cfg evs).reading_ok rid rd hrd
  obtain ⟨a, b, rid', resp, ep, hab, p, hp, hpk, hst, hg, hs, hl, hb, -⟩ :=
    present_hist cfg evs rd.key e (Or.inr (Or.inr ⟨rid, rd, hrd, rfl, hre⟩))
  have hgate := storeGate_some hg
  refine ⟨rd, hrd, hre, reading_hist cfg evs rid rd hrd, a, b, rid', resp, ep, p, hab, hp, hpk,
    hst, ?_, ?_, layer_hit_eq_miss cfg p resp rd.req e (lookupKey_some hk).1 hg hs⟩
  · simp only [hitServed, missServed, hs, hl, hb, hgate.2.2.2.2.2.1]
  · intro t
    rw [hgate.2.2.2.2.2.2.2.2.2]
    unfold headerTags pageTags
    split
    · rfl
    · simp only [List.mem_cons]
      constructor
      · rintro (h | h | h)
        · exact Or.inl h
        · exact Or.inl h
        · exact Or.inr h
      · rintro (h | h)
        · exact Or.inl h
        · exact Or.inr (Or.inr h)

end Trovato.PageCache
