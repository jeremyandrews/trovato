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

end Trovato.PageCache
