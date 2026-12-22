import Trovato.GatherPaging

/-!
# What the Gather paging plan guarantees (B400b)

Theorems about `Trovato.GatherPaging.plan`; see `Trovato/GatherPaging.lean`.
-/

namespace Trovato.GatherPaging

open Trovato.Access

/-! ## The k-th visible row's position -/

theorem visibleAt_some (l : List Row) (k q : Nat) (h : visibleAt l k = some q) :
    q < l.length ∧ ((l.take q).filter Row.visible).length = k := by
  induction l generalizing k q with
  | nil => simp [visibleAt] at h
  | cons r t ih =>
    by_cases hv : r.visible = true
    · cases k with
      | zero =>
        simp [visibleAt, hv] at h
        subst h; simp
      | succ k =>
        simp only [visibleAt, hv, ite_true, Option.map_eq_some_iff] at h
        obtain ⟨q', hq', rfl⟩ := h
        obtain ⟨h1, h2⟩ := ih k q' hq'
        simp [List.take_succ_cons, hv, h2]
        omega
    · simp only [visibleAt, hv, Bool.false_eq_true, ite_false, Option.map_eq_some_iff] at h
      obtain ⟨q', hq', rfl⟩ := h
      obtain ⟨h1, h2⟩ := ih k q' hq'
      simp [List.take_succ_cons, hv, h2]
      omega

theorem visibleAt_none (l : List Row) (k : Nat) (h : visibleAt l k = none) :
    (l.filter Row.visible).length ≤ k := by
  induction l generalizing k with
  | nil => simp
  | cons r t ih =>
    by_cases hv : r.visible = true
    · cases k with
      | zero => simp [visibleAt, hv] at h
      | succ k =>
        simp only [visibleAt, hv, ite_true, Option.map_eq_none_iff] at h
        have := ih k h
        simp [hv]; omega
    · simp only [visibleAt, hv, Bool.false_eq_true, ite_false, Option.map_eq_none_iff] at h
      have := ih k h
      simp [hv]; omega

/-- A visible row at position `q`: `visibleAt` finds it. Needed for the count
through `q`. -/
theorem visibleAt_elem (l : List Row) (k q : Nat) (h : visibleAt l k = some q) :
    ∃ r, l[q]? = some r ∧ r.visible = true := by
  induction l generalizing k q with
  | nil => simp [visibleAt] at h
  | cons r t ih =>
    by_cases hv : r.visible = true
    · cases k with
      | zero =>
        simp [visibleAt, hv] at h; subst h; simp [hv]
      | succ k =>
        simp only [visibleAt, hv, ite_true, Option.map_eq_some_iff] at h
        obtain ⟨q', hq', rfl⟩ := h
        obtain ⟨r', h1, h2⟩ := ih k q' hq'
        exact ⟨r', by simpa using h1, h2⟩
    · simp only [visibleAt, hv, Bool.false_eq_true, ite_false, Option.map_eq_some_iff] at h
      obtain ⟨q', hq', rfl⟩ := h
      obtain ⟨r', h1, h2⟩ := ih k q' hq'
      exact ⟨r', by simpa using h1, h2⟩

theorem visibleAt_mono (l : List Row) (k k' q q' : Nat) (h : visibleAt l k = some q)
    (h' : visibleAt l k' = some q') (hk : k ≤ k') : q ≤ q' := by
  induction l generalizing k k' q q' with
  | nil => simp [visibleAt] at h
  | cons r t ih =>
    by_cases hv : r.visible = true
    · cases k with
      | zero => simp [visibleAt, hv] at h; omega
      | succ k =>
        cases k' with
        | zero => omega
        | succ k' =>
          simp only [visibleAt, hv, ite_true, Option.map_eq_some_iff] at h h'
          obtain ⟨a, ha, rfl⟩ := h
          obtain ⟨b, hb, rfl⟩ := h'
          have := ih k k' a b ha hb (by omega)
          omega
    · simp only [visibleAt, hv, Bool.false_eq_true, ite_false, Option.map_eq_some_iff] at h h'
      obtain ⟨a, ha, rfl⟩ := h
      obtain ⟨b, hb, rfl⟩ := h'
      have := ih k k' a b ha hb hk
      omega

/-- Filtering the rest after position `q` drops the `k` visible rows before. -/
theorem drop_filter_of_visibleAt (l : List Row) (k q : Nat) (h : visibleAt l k = some q) :
    (l.drop q).filter Row.visible = (l.filter Row.visible).drop k := by
  obtain ⟨_, hc⟩ := visibleAt_some l k q h
  have e : l.filter Row.visible = (l.take q).filter Row.visible ++ (l.drop q).filter Row.visible := by
    rw [← List.filter_append, List.take_append_drop]
  rw [e, List.drop_left' hc]


/-! ## One order -/

theorem eq_of_nodup_map {α β : Type} (f : α → β) (l : List α) (h : (l.map f).Nodup) (a b : α)
    (ha : a ∈ l) (hb : b ∈ l) (hf : f a = f b) : a = b := by
  induction l with
  | nil => simp at ha
  | cons x t ih =>
    simp only [List.map_cons, List.nodup_cons, List.mem_map] at h
    obtain ⟨h1, h2⟩ := h
    simp only [List.mem_cons] at ha hb
    rcases ha with rfl | ha <;> rcases hb with rfl | hb
    · rfl
    · exact absurd ⟨b, hb, hf.symm⟩ h1
    · exact absurd ⟨a, ha, hf⟩ h1
    · exact ih h2 ha hb

/-- Two rows the order puts each before the other are one row: the `id` is
what breaks the tie. -/
theorem before_antisymm (db : Db) (a b : Row) (ha : a ∈ db.rows) (hb : b ∈ db.rows)
    (h1 : before a b = true) (h2 : before b a = true) : a = b := by
  apply eq_of_nodup_map (·.id) db.rows db.ids_unique a b ha hb
  simp only [before, Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq] at h1 h2
  omega

/-- Every query the database answers returns the same list: sorted by the
key and the unique `id`, the order is unique, so no two queries (a count scan
and a window, or two pages) disagree on a tie. -/
theorem ord_eq (db : Db) (i j : Nat) : db.ord i = db.ord j :=
  List.Perm.eq_of_pairwise
    (fun a b ha hb h1 h2 =>
      before_antisymm db a b ((db.perm i).subset ha) ((db.perm j).subset hb) h1 h2)
    (db.sorted i) (db.sorted j) ((db.perm i).trans (db.perm j).symm)

theorem fetch_eq (db : Db) (c : Nat) (w : Window) : fetch db c w = fetch db 0 w := by
  simp [fetch, ord_eq db c 0]


/-! ## The windows keep the first rows the viewer may see -/

theorem foldl_offer (size : Nat) (batch kept : List Row) (h : kept.length ≤ size) :
    batch.foldl (offer size) kept = kept ++ (batch.filter Row.visible).take (size - kept.length) := by
  induction batch generalizing kept with
  | nil => simp
  | cons r t ih =>
    simp only [List.foldl_cons]
    by_cases hf : size ≤ kept.length
    · have : kept.length = size := by omega
      have e : offer size kept r = kept := by simp [offer, hf]
      rw [e, ih kept h]; simp [this]
    · by_cases hv : r.visible = true
      · have e : offer size kept r = kept ++ [r] := by simp [offer, hf, hv]
        rw [e, ih (kept ++ [r]) (by simp; omega)]
        simp only [List.filter_cons, hv, ite_true, List.length_append, List.length_singleton]
        have : size - kept.length = (size - (kept.length + 1)) + 1 := by omega
        rw [this, List.take_succ_cons]
        simp
      · have e : offer size kept r = kept := by simp [offer, hf, hv]
        rw [e, ih kept h]; simp [hv]

theorem take_filter_cover (T : List Row) (L size : Nat)
    (h : size ≤ ((T.take L).filter Row.visible).length ∨ T.length ≤ L) :
    ((T.take L).filter Row.visible).take size = (T.filter Row.visible).take size := by
  rcases h with h | h
  · have e : T.filter Row.visible = (T.take L).filter Row.visible ++ (T.drop L).filter Row.visible := by
      rw [← List.filter_append, List.take_append_drop]
    rw [e, List.take_append_of_le_length h]
  · rw [List.take_of_length_le h]

/-- Rows of the count scan before position `i` are the same rows of the whole
answer. -/
theorem scan_window (c : List Row) (M s L : Nat) (h : s + L ≤ M) :
    ((c.take M).drop s).take L = (c.drop s).take L := by
  rw [List.drop_take, List.take_take]
  congr 1
  omega


theorem pred_mul_add (page size : Nat) (hp : 0 < page) : (page - 1) * size + size = page * size := by
  cases page with
  | zero => omega
  | succ n => simp [Nat.succ_mul]

/-- The first window covers the page: it reaches the page's last row when the
scan saw it, else the scan's end. So its first visible `size` rows are the
page's rows the scan holds. -/
theorem first_window (S : List Row) (s page size L w0 : Nat)
    (hs : 0 < size) (hp : 0 < page) (hstart : visibleAt S ((page - 1) * size) = some s)
    (hL : L = min (max w0 (((visibleAt S (page * size - 1)).map (· + 1)).getD S.length - s))
      (S.length - s)) :
    size ≤ (((S.drop s).take L).filter Row.visible).length ∨ (S.drop s).length ≤ L := by
  obtain ⟨hs1, hc1⟩ := visibleAt_some S _ s hstart
  cases hq : visibleAt S (page * size - 1) with
  | none =>
    right
    simp only [hq, Option.map_none, Option.getD_none] at hL
    simp only [hL, List.length_drop]; omega
  | some q =>
    left
    obtain ⟨hq1, hc2⟩ := visibleAt_some S _ q hq
    obtain ⟨r, hr, hrv⟩ := visibleAt_elem S _ q hq
    have hpm := pred_mul_add page size hp
    have hle : s ≤ q := visibleAt_mono S _ _ _ _ hstart hq (by omega)
    have hcq : ((S.take (q + 1)).filter Row.visible).length = page * size := by
      rw [List.take_add_one, List.filter_append]
      simp [hr, hrv, hc2]
      omega
    have hsplit : S.take (q + 1) = S.take s ++ (S.drop s).take (q + 1 - s) := by
      rw [← List.take_add]; congr 1; omega
    rw [hsplit, List.filter_append] at hcq
    simp only [List.length_append] at hcq
    have hcm : size ≤ (((S.drop s).take (q + 1 - s)).filter Row.visible).length := by omega
    simp only [hq, Option.map_some, Option.getD_some] at hL
    have hL2 : q + 1 - s ≤ L := by
      rw [hL]; have := List.length_drop (l := S) (i := s); omega
    have hsplit2 : (S.drop s).take L =
        (S.drop s).take (q + 1 - s) ++ ((S.drop s).drop (q + 1 - s)).take (L - (q + 1 - s)) := by
      rw [← List.take_add]; congr 1; omega
    rw [hsplit2, List.filter_append]
    simp only [List.length_append]
    omega


theorem runWindows_stop (db : Db) (cfg : Config) (page size : Nat) (S : List Row) (s n : Nat)
    (st : State) (h : nextWindow cfg page size S s st = none) :
    runWindows db cfg page size S s n st = st := by
  cases n <;> simp [runWindows, h]

/-- The state the planner starts its windows in. -/
def initial (cfg : Config) (size : Nat) : State :=
  { kept := [], scanned := 0, round := 0, window := size * cfg.fetch_factor, exhausted := false }

/-- What the windows loop leaves, for a page whose first row the scan found:
the page's rows the scan holds, no short read, and either a full page or the
scan read to its end. A backfill round past the first never reads more. -/
theorem runWindows_closed (db : Db) (cfg : Config) (page size s : Nat) (S : List Row)
    (hR : 1 ≤ cfg.max_backfill_rounds) (hs : 0 < size) (hp : 0 < page)
    (hS : S = fetch db 0 ⟨0, cfg.max_scan⟩)
    (hstart : visibleAt S ((page - 1) * size) = some s) :
    let st := runWindows db cfg page size S s cfg.max_backfill_rounds (initial cfg size)
    st.kept = ((S.drop s).filter Row.visible).take size ∧ st.exhausted = false ∧
      (size ≤ st.kept.length ∨ S.length ≤ s + st.scanned) := by
  intro st
  obtain ⟨hs1, hc1⟩ := visibleAt_some S _ s hstart
  obtain ⟨R', hR'⟩ : ∃ R', cfg.max_backfill_rounds = R' + 1 := ⟨cfg.max_backfill_rounds - 1, by omega⟩
  obtain ⟨L, hL⟩ : ∃ L, L = min (max (size * cfg.fetch_factor)
      (((visibleAt S (page * size - 1)).map (· + 1)).getD S.length - s)) (S.length - s) := ⟨_, rfl⟩
  have hnw : nextWindow cfg page size S s (initial cfg size)
      = some (⟨s, L⟩, { initial cfg size with round := 1 }) := by
    have h1 : ¬ (size ≤ 0) := by omega
    have h2 : ¬ (S.length ≤ s) := by omega
    have h3 : ¬ (cfg.max_backfill_rounds ≤ 0) := by omega
    simp [nextWindow, initial, pageFull, h1, h2, h3, hL]
  have hLle : L ≤ S.length - s := by rw [hL]; exact Nat.min_le_right _ _
  have hMS : S.length ≤ cfg.max_scan := by
    rw [hS]; simp [fetch]; omega
  -- the one window
  have hbatch : fetch db 1 ⟨s, L⟩ = (S.drop s).take L := by
    rw [fetch_eq, hS]
    simp only [fetch, List.drop_zero]
    rw [scan_window _ _ _ _ (by omega)]
  have hblen : ((S.drop s).take L).length = L := by simp; omega
  have hcov := first_window S s page size L (size * cfg.fetch_factor) hs hp hstart hL
  have hcover := take_filter_cover (S.drop s) L size hcov
  have hdrop := drop_filter_of_visibleAt S _ s hstart
  have hkept : ((((S.drop s).take L).filter Row.visible).take size) =
      ((S.drop s).filter Row.visible).take size := hcover
  have hkf : (((S.drop s).take L).foldl (offer size) []) = ((S.drop s).filter Row.visible).take size := by
    rw [foldl_offer size _ [] (by simp)]
    simpa using hkept
  simp only [st]
  rw [hR']
  simp only [runWindows, hnw, hbatch]
  have hdone : size ≤ (((S.drop s).filter Row.visible).take size).length ∨ S.length ≤ s + (0 + L) := by
    rcases hcov with h | h
    · left
      rw [← hkept]; simp; omega
    · right; simp at h; omega
  have hstop := runWindows_stop db cfg page size S s R'
    { kept := List.foldl (offer size) (initial cfg size).kept (List.take L (List.drop s S)),
      scanned := (initial cfg size).scanned + (List.take L (List.drop s S)).length, round := 1,
      window := (initial cfg size).window * 2,
      exhausted := (initial cfg size).exhausted ||
        Decidable.decide ((List.take L (List.drop s S)).length < L) } (by
    simp only [nextWindow]
    rw [if_pos]
    simp only [pageFull, initial, hkf, hblen, Bool.or_eq_true, decide_eq_true_eq]
    rcases hdone with h | h
    · exact Or.inl (Or.inl (Or.inl h))
    · exact Or.inl (Or.inl (Or.inr (by omega))))
  rw [hstop]
  simp only [initial, hkf, hblen]
  exact ⟨trivial, by simp, hdone⟩


/-! ## The canonical order -/

theorem before_trans (a b c : Row) (h1 : before a b = true) (h2 : before b c = true) :
    before a c = true := by
  simp only [before, Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq] at *
  omega

theorem before_total (a b : Row) : (before a b || before b a) = true := by
  simp only [before, Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq]
  omega

/-- What every query returns: the rows sorted by `ORDER BY key, id`. -/
theorem ord_eq_orderRows (db : Db) (i : Nat) : db.ord i = orderRows db.rows :=
  List.Perm.eq_of_pairwise
    (fun a b ha hb h1 h2 =>
      before_antisymm db a b ((db.perm i).subset ha)
        ((List.mergeSort_perm db.rows before).subset hb) h1 h2)
    (db.sorted i) (List.pairwise_mergeSort before_trans before_total db.rows)
    ((db.perm i).trans (List.mergeSort_perm db.rows before).symm)

theorem orderRows_perm (db : Db) : (orderRows db.rows).Perm db.rows :=
  List.mergeSort_perm db.rows before

/-! ## The plan, in closed form -/

/-- The rows the counting scan reads. -/
theorem scan_eq (db : Db) (cfg : Config) :
    fetch db 0 ⟨0, cfg.max_scan⟩ = (orderRows db.rows).take cfg.max_scan := by
  simp [fetch, ord_eq_orderRows db 0]

theorem scan_length (db : Db) (cfg : Config) :
    (fetch db 0 ⟨0, cfg.max_scan⟩).length = min cfg.max_scan (db.rows.length) := by
  rw [scan_eq]; simp [(orderRows_perm db).length_eq, Nat.min_comm]

/-- A page is the filtered rows the scan reads, dropped and taken; the rest of
the plan's numbers follow from it. -/
theorem plan_rows (db : Db) (cfg : Config) (page size : Nat) (hR : 1 ≤ cfg.max_backfill_rounds)
    (hs : 0 < size) (hp : 0 < page) :
    (plan db cfg page size).rows =
      (((fetch db 0 ⟨0, cfg.max_scan⟩).filter Row.visible).drop ((page - 1) * size)).take size := by
  unfold plan
  cases hv : visibleAt (fetch db 0 ⟨0, cfg.max_scan⟩) ((page - 1) * size) with
  | none =>
    have := visibleAt_none _ _ hv
    simp only [hv]
    rw [List.drop_of_length_le this]; simp
  | some s =>
    have h := runWindows_closed db cfg page size s _ hR hs hp rfl hv
    unfold initial at h
    simp only [hv]
    rw [h.1, drop_filter_of_visibleAt _ _ s hv]


/-- Where a page is complete: there are fewer candidates than `max_scan`, so the
scan reads them all and knows it (a scan that fills its cap cannot tell its
last candidate from one more), or the scan holds every visible row through
the page's last. Past it the page is
cut short by the scan cap (`max_scan`), and says so. -/
def InRegion (db : Db) (cfg : Config) (page size : Nat) : Prop :=
  db.rows.length < cfg.max_scan ∨
    page * size ≤ ((((orderRows db.rows).take cfg.max_scan)).filter Row.visible).length

/-- A page is flagged as capped exactly when it lies outside the region. -/
theorem plan_capped (db : Db) (cfg : Config) (page size : Nat)
    (hR : 1 ≤ cfg.max_backfill_rounds) (hs : 0 < size) (hp : 0 < page) :
    (plan db cfg page size).capped = true ↔ ¬ InRegion db cfg page size := by
  have hscan := scan_eq db cfg
  have hlen := scan_length db cfg
  have hpm := pred_mul_add page size hp
  unfold plan
  cases hv : visibleAt (fetch db 0 ⟨0, cfg.max_scan⟩) ((page - 1) * size) with
  | none =>
    have := visibleAt_none _ _ hv
    rw [hscan] at this hlen
    simp only [hv]
    simp only [InRegion, Bool.and_eq_true, Bool.not_eq_true', decide_eq_false_iff_not, decide_eq_true_eq, hlen]
    rw [hscan]
    simp only [hlen] 
    omega
  | some s =>
    have h := runWindows_closed db cfg page size s _ hR hs hp rfl hv
    unfold initial at h
    obtain ⟨h1, h2, h3⟩ := h
    simp only [hv, pageFull, h2]
    generalize hst : runWindows db cfg page size (fetch db 0 ⟨0, cfg.max_scan⟩) s
      cfg.max_backfill_rounds { kept := [], scanned := 0, round := 0, window := size * cfg.fetch_factor, exhausted := false } = st at h1 h3 ⊢
    have hk : st.kept.length = min size (((fetch db 0 ⟨0, cfg.max_scan⟩).filter Row.visible).length - (page - 1) * size) := by
      rw [h1, drop_filter_of_visibleAt _ _ s hv]; simp
    unfold InRegion
    rw [← hscan]
    simp only [Bool.and_eq_true, Bool.not_eq_true', Bool.not_false, Bool.true_and, Bool.not_and, Bool.or_eq_true,
      Bool.not_eq_true, decide_eq_false_iff_not, decide_eq_true_eq]
    rw [hlen] at *
    generalize (page - 1) * size = a at *
    generalize page * size = b at *
    simp only [and_true]
    omega


/-! ## The theorems -/

/-- The rows the scan reads and decides are a prefix of all the visible rows:
`visible (take M c) ++ visible (drop M c) = visible c`. -/
theorem visible_split (c : List Row) (M : Nat) :
    (c.take M).filter Row.visible ++ (c.drop M).filter Row.visible = c.filter Row.visible := by
  rw [← List.filter_append, List.take_append_drop]

theorem pagination_prefix (F R : List Row) (a size : Nat) :
    ((F ++ R).drop a).take size =
      (F.drop a).take size ++ (R.drop (a - F.length)).take (size - (F.length - a)) := by
  rw [List.drop_append, List.take_append]
  simp

/-- Whether the plan calls its total a lower bound: the scan was cut by its cap. -/
theorem plan_lower_bound (db : Db) (cfg : Config) (page size : Nat) :
    (plan db cfg page size).total_is_lower_bound = true ↔ cfg.max_scan ≤ db.rows.length := by
  have hlen := scan_length db cfg
  unfold plan
  cases hv : visibleAt (fetch db 0 ⟨0, cfg.max_scan⟩) ((page - 1) * size) <;>
    simp only [hv, hlen] <;> simp <;> omega

/-- **Paging equivalence.** Where the scan reaches the page (the candidates
are fewer than `max_scan`, or the scan holds every visible row through the page's
last), page N of the plan is exactly `((rows.filter visible).drop ((N-1) *
size)).take size` of the rows in `ORDER BY key, id` order, and the page is not
flagged as capped. -/
theorem paging_equivalence (db : Db) (cfg : Config) (page size : Nat)

    (hR : 1 ≤ cfg.max_backfill_rounds) (hs : 0 < size) (hp : 0 < page)
    (hin : InRegion db cfg page size) :
    (plan db cfg page size).rows = filterThenPaginate (orderRows db.rows) page size ∧
      (plan db cfg page size).capped = false := by
  refine ⟨?_, ?_⟩
  · rw [plan_rows db cfg page size hR hs hp, scan_eq, filterThenPaginate,
      ← visible_split (orderRows db.rows) cfg.max_scan, pagination_prefix]
    have hpm := pred_mul_add page size hp
    rcases hin with h | h
    · have : (orderRows db.rows).drop cfg.max_scan = [] := by
        apply List.drop_of_length_le; rw [(orderRows_perm db).length_eq]; omega
      simp [this]
    · have : size - ((((orderRows db.rows).take cfg.max_scan).filter Row.visible).length
          - (page - 1) * size) = 0 := by omega
      simp [this]
  · have := plan_capped db cfg page size hR hs hp
    cases hc : (plan db cfg page size).capped
    · rfl
    · exact absurd hin (this.mp hc)

/-- **Past the scan cap.** Where the scan stops short of the page (at least
`max_scan` candidates, fewer visible rows in the first `max_scan` than the
page's last needs), the plan returns the page's first rows the scan decided,
in order, flags the page as capped and its total as a lower bound; it never
returns a row of another page. -/
theorem paging_past_cap (db : Db) (cfg : Config) (page size : Nat)
    (hR : 1 ≤ cfg.max_backfill_rounds) (hs : 0 < size) (hp : 0 < page)
    (hout : ¬ InRegion db cfg page size) :
    (plan db cfg page size).rows <+: filterThenPaginate (orderRows db.rows) page size ∧
      (plan db cfg page size).capped = true ∧
      (plan db cfg page size).total_is_lower_bound = true := by
  refine ⟨?_, (plan_capped db cfg page size hR hs hp).mpr hout, ?_⟩
  · rw [plan_rows db cfg page size hR hs hp, scan_eq, filterThenPaginate,
      ← visible_split (orderRows db.rows) cfg.max_scan, pagination_prefix]
    exact List.prefix_append _ _
  · rw [plan_lower_bound]
    simp only [InRegion, not_or] at hout
    omega

/-- **No denied row escapes.** Every row of a page satisfies the access
decision (`decide_item_access` allows it). -/
theorem no_denied_row_escapes (db : Db) (cfg : Config) (page size : Nat)
    (hR : 1 ≤ cfg.max_backfill_rounds) (hs : 0 < size) (hp : 0 < page) :
    ∀ r ∈ (plan db cfg page size).rows, (decide_item_access r.facts).allowed = true := by
  intro r hr
  rw [plan_rows db cfg page size hR hs hp] at hr
  have h1 := List.mem_of_mem_take hr
  have h2 := List.mem_of_mem_drop h1
  have := (List.mem_filter.mp h2).2
  simpa [Row.visible] using this

/-- **No skip, no repeat.** Where page K is in the region, the pages 1 to K
laid end to end are the first `K * size` rows the viewer may see, in order:
a prefix of the filtered list, with no row twice. -/
theorem no_skip_no_repeat (db : Db) (cfg : Config) (size K : Nat)
    (hR : 1 ≤ cfg.max_backfill_rounds) (hs : 0 < size)
    (hin : InRegion db cfg K size) :
    (List.range K).flatMap (fun i => (plan db cfg (i + 1) size).rows) =
        ((orderRows db.rows).filter Row.visible).take (K * size) ∧
      (((List.range K).flatMap (fun i => (plan db cfg (i + 1) size).rows)).map (·.id)).Nodup := by
  have hall : ∀ n, n ≤ K → (List.range n).flatMap (fun i => (plan db cfg (i + 1) size).rows) =
      ((orderRows db.rows).filter Row.visible).take (n * size) := by
    intro n
    induction n with
    | zero => intro _; simp
    | succ n ih =>
      intro hn
      have hreg : InRegion db cfg (n + 1) size := by
        rcases hin with h | h
        · exact Or.inl h
        · right
          have : (n + 1) * size ≤ K * size := Nat.mul_le_mul_right size hn
          omega
      rw [List.range_succ, List.flatMap_append, ih (by omega)]
      simp only [List.flatMap_cons, List.flatMap_nil, List.append_nil]
      rw [(paging_equivalence db cfg (n + 1) size hR hs (by omega) hreg).1]
      simp only [filterThenPaginate, Nat.add_sub_cancel, Nat.succ_mul]
      rw [List.take_add]
  have hK' := hall K (Nat.le_refl K)
  refine ⟨hK', ?_⟩
  rw [hK']
  have hnd : ((orderRows db.rows).map (·.id)).Nodup :=
    ((orderRows_perm db).map _).nodup_iff.mpr db.ids_unique
  have hsub : (((orderRows db.rows).filter Row.visible).take (K * size)).Sublist (orderRows db.rows) :=
    (List.take_sublist _ _).trans (List.filter_sublist)
  exact (hsub.map _).nodup hnd

/-- **No skip, no repeat, every K.** For every K, inside the scan cap or past
it, the pages 1 to K laid end to end are a prefix of the rows the viewer may
see, in order, with no row twice. -/
theorem no_skip_no_repeat_prefix (db : Db) (cfg : Config) (size K : Nat)
    (hR : 1 ≤ cfg.max_backfill_rounds) (hs : 0 < size) :
    (List.range K).flatMap (fun i => (plan db cfg (i + 1) size).rows) <+:
        (orderRows db.rows).filter Row.visible ∧
      (((List.range K).flatMap (fun i => (plan db cfg (i + 1) size).rows)).map (·.id)).Nodup := by
  have hall : ∀ n, (List.range n).flatMap (fun i => (plan db cfg (i + 1) size).rows) =
      ((fetch db 0 ⟨0, cfg.max_scan⟩).filter Row.visible).take (n * size) := by
    intro n
    induction n with
    | zero => simp
    | succ n ih =>
      rw [List.range_succ, List.flatMap_append, ih]
      simp only [List.flatMap_cons, List.flatMap_nil, List.append_nil]
      rw [plan_rows db cfg (n + 1) size hR hs (by omega)]
      simp only [Nat.add_sub_cancel, Nat.succ_mul]
      rw [List.take_add]
  rw [hall K, scan_eq]
  have hpre : ((((orderRows db.rows).take cfg.max_scan).filter Row.visible).take (K * size)) <+:
      (orderRows db.rows).filter Row.visible := by
    refine (List.take_prefix _ _).trans ?_
    rw [← visible_split (orderRows db.rows) cfg.max_scan]
    exact List.prefix_append _ _
  refine ⟨hpre, ?_⟩
  have hnd : ((orderRows db.rows).map (·.id)).Nodup :=
    ((orderRows_perm db).map _).nodup_iff.mpr db.ids_unique
  exact ((hpre.sublist.trans List.filter_sublist).map _).nodup hnd


/-- The rebuilt item and the full item give the same access facts, for a
gather whose projections leave every access column the item's own. -/
theorem reconstruction_facts (env : Env) (operation : String) (item : Item)
    (fields : List Projection) (stand : AccessColumns)
    (hown : ∀ col ∈ ACCESS_COLUMNS, ownColumn fields col = true) :
    accessFacts env operation (Item.rebuild (item.projectedColumns fields stand)) =
      accessFacts env operation item := by
  have hid := hown "id" (by simp [ACCESS_COLUMNS])
  have hty := hown "type" (by simp [ACCESS_COLUMNS])
  have hst := hown "status" (by simp [ACCESS_COLUMNS])
  have hau := hown "author_id" (by simp [ACCESS_COLUMNS])
  have hsg := hown "stage_id" (by simp [ACCESS_COLUMNS])
  simp only [Item.projectedColumns, hid, hty, hst, hau, hsg, ite_true]
  rfl

/-- **Reconstruction soundness.** For a gather whose projections leave every
access column the item's own, the item rebuilt from the row is decided as
the full item is. -/
theorem reconstruction_sound (env : Env) (operation : String) (item : Item)
    (fields : List Projection) (stand : AccessColumns)
    (hown : ∀ col ∈ ACCESS_COLUMNS, ownColumn fields col = true) :
    (decide_item_access
        (accessFacts env operation (Item.rebuild (item.projectedColumns fields stand)))).allowed =
      (decide_item_access (accessFacts env operation item)).allowed := by
  rw [reconstruction_facts env operation item fields stand hown]

/-- A gather that projects nothing but the base table's columns under their
own names (`SELECT item.*` among them) leaves every access column its own. -/
theorem ownColumn_of_plain (fields : List Projection)
    (h : ∀ f ∈ fields, f.label = none ∧ f.table_alias = none ∧ ∀ c, f.field_name ≠ "fields." ++ c)
    (col : String) : ownColumn fields col = true := by
  simp only [ownColumn, List.all_eq_true]
  intro f hf
  obtain ⟨hl, ht, hp⟩ := h f hf
  have hpre : (f.field_name == "fields." ++ col) = false := beq_eq_false_iff_ne.mpr (hp col)
  by_cases hn : f.field_name = col
  · simp [Projection.isBase, hn, ht]
  · simp [Projection.shadows, Projection.isBase, hl, hpre, hn]

/-- **Reconstruction past a shadowed column.** Where a projection takes the
name of an access column and is not that base column, the rebuilt item reads
that projection's value (`stand`), not the item's: the access pass then decides
on the stand in. -/
theorem reconstruction_shadowed (item : Item) (fields : List Projection) (stand : AccessColumns) :
    (ownColumn fields "id" = false → (Item.rebuild (item.projectedColumns fields stand)).id = stand.id) ∧
    (ownColumn fields "type" = false →
      (Item.rebuild (item.projectedColumns fields stand)).item_type = stand.item_type) ∧
    (ownColumn fields "status" = false →
      (Item.rebuild (item.projectedColumns fields stand)).status = stand.status) ∧
    (ownColumn fields "author_id" = false →
      (Item.rebuild (item.projectedColumns fields stand)).author_id = stand.author_id) ∧
    (ownColumn fields "stage_id" = false →
      (Item.rebuild (item.projectedColumns fields stand)).stage_id = stand.stage_id) := by
  refine ⟨?_, ?_, ?_, ?_, ?_⟩ <;> intro h <;> simp [Item.rebuild, Item.projectedColumns, h]


/-- The database over `rows` with the order `ORDER BY key, id`, when the ids
are unique: what the oracle runs the plan on. -/
def Db.ofRows (rows : List Row) (h : (rows.map (·.id)).Nodup) : Db where
  rows := rows
  ord := fun _ => orderRows rows
  ids_unique := h
  perm := fun _ => List.mergeSort_perm rows before
  sorted := fun _ => List.pairwise_mergeSort before_trans before_total rows

end Trovato.GatherPaging
