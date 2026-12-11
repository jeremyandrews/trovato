import Trovato.EdgeCache

/-!
# What the edge cache headers guarantee

Theorems about `Trovato.EdgeCache.layer`, the model of the Rust edge cache
header decision. The differential test checks that the Rust gives the same
headers as the model on generated requests and responses; that is testing,
not a proof that the two are equal. `verification/README.md` says each in
plain words.

The file has three parts: lemmas about lists and characters, lemmas about
the merge and the layer, then the six theorems.
-/

namespace Trovato.EdgeCache

/-! ## Lemmas: lists and characters -/

theorem mem_of_mem_dropWhile {p : Char → Bool} {c : Char} :
    ∀ {l : List Char}, c ∈ l.dropWhile p → c ∈ l
  | [], h => h
  | x :: xs, h => by
    simp only [List.dropWhile] at h
    split at h
    · exact List.mem_cons_of_mem _ (mem_of_mem_dropWhile h)
    · exact h

theorem mem_of_mem_trim {c : Char} {l : List Char} (h : c ∈ trim l) : c ∈ l := by
  unfold trim at h
  rw [List.mem_reverse] at h
  exact mem_of_mem_dropWhile (List.mem_reverse.mp (mem_of_mem_dropWhile h))

theorem length_dropWhile_le (p : Char → Bool) :
    ∀ l : List Char, (l.dropWhile p).length ≤ l.length
  | [] => by simp
  | x :: xs => by
    simp only [List.dropWhile]
    split
    · have := length_dropWhile_le p xs
      simp; omega
    · simp

theorem dropWhile_idem (p : Char → Bool) :
    ∀ l : List Char, (l.dropWhile p).dropWhile p = l.dropWhile p
  | [] => rfl
  | x :: xs => by
    by_cases hx : p x = true
    · simp [List.dropWhile, hx, dropWhile_idem p xs]
    · simp [List.dropWhile, hx]

theorem dropWhile_of_head {p : Char → Bool} :
    ∀ {l : List Char}, l.dropWhile p = l → ∀ {l' s}, l = l' ++ s → l'.dropWhile p = l'
  | [], _, l', s, h => by
    cases l' with
    | nil => rfl
    | cons _ _ => simp at h
  | x :: xs, hd, l', s, h => by
    cases l' with
    | nil => rfl
    | cons y ys =>
      simp only [List.cons_append, List.cons.injEq] at h
      obtain ⟨rfl, -⟩ := h
      have hx : p x = false := by
        cases hp : p x
        · rfl
        · have := congrArg List.length hd
          simp [List.dropWhile, hp] at this
          have := length_dropWhile_le p xs
          omega
      simp [List.dropWhile, hx]

theorem trim_idem (l : List Char) : trim (trim l) = trim l := by
  unfold trim
  generalize hy : l.dropWhile isOws = y
  have hy' : y.dropWhile isOws = y := by rw [← hy, dropWhile_idem]
  have split : (y.reverse.dropWhile isOws).reverse ++
      (y.reverse.takeWhile isOws).reverse = y := by
    rw [← List.reverse_append, List.takeWhile_append_dropWhile, List.reverse_reverse]
  rw [dropWhile_of_head hy' split.symm, List.reverse_reverse, dropWhile_idem]

theorem trim_ows_cons (w : List Char) : trim (' ' :: w) = trim w := by
  simp [trim, List.dropWhile, isOws]

theorem splitComma_no_comma :
    ∀ {l w : List Char}, w ∈ splitComma l → ∀ c ∈ w, c ≠ ','
  | [], w, h => by simp [splitComma] at h; subst h; simp
  | x :: xs, w, h => by
    simp only [splitComma] at h
    split at h
    · simp only [List.mem_cons] at h
      rcases h with rfl | h
      · simp
      · exact splitComma_no_comma h
    · rename_i hx
      have ih := @splitComma_no_comma xs
      split at h
      · rename_i heq
        simp at h; subst h; simp; exact hx
      · rename_i v vs heq
        simp only [List.mem_cons] at h
        rcases h with rfl | h
        · intro c hc
          simp only [List.mem_cons] at hc
          rcases hc with rfl | hc
          · exact hx
          · exact ih (by rw [heq]; simp) c hc
        · exact ih (by rw [heq]; simp [h])

theorem splitComma_of_no_comma :
    ∀ {a : List Char}, (∀ c ∈ a, c ≠ ',') → splitComma a = [a]
  | [], _ => rfl
  | x :: xs, h => by
    have hx : x ≠ ',' := h x (by simp)
    have ih := splitComma_of_no_comma (a := xs) (fun c hc => h c (by simp [hc]))
    simp [splitComma, hx, ih]

theorem splitComma_append :
    ∀ {a : List Char} (b : List Char), (∀ c ∈ a, c ≠ ',') →
      splitComma (a ++ ',' :: b) = a :: splitComma b
  | [], b, _ => by simp [splitComma]
  | x :: xs, b, h => by
    have hx : x ≠ ',' := h x (by simp)
    have ih := splitComma_append (a := xs) b (fun c hc => h c (by simp [hc]))
    simp [splitComma, hx, ih]

/-- A member as written: not empty, no comma, nothing to trim. -/
def Good (w : List Char) : Prop := w ≠ [] ∧ (∀ c ∈ w, c ≠ ',') ∧ trim w = w

theorem splitComma_joinComma :
    ∀ {w : List Char} {ws : List (List Char)}, (∀ x ∈ w :: ws, Good x) →
      splitComma (joinComma (w :: ws)) = w :: ws.map (' ' :: ·)
  | w, [], hg => by
    simp [joinComma, splitComma_of_no_comma (hg w (by simp)).2.1]
  | w, v :: vs, hg => by
    have hw := (hg w (by simp)).2.1
    have ih := splitComma_joinComma (w := v) (ws := vs) (fun x hx => hg x (by simp_all))
    simp only [joinComma]
    rw [splitComma_append _ hw]
    simp only [splitComma, Char.reduceEq, ↓reduceIte] at ih ⊢
    rw [ih]
    simp

/-- The members of one line written by `joinComma` are the members joined. -/
theorem members_joinComma {ws : List (List Char)} (hg : ∀ w ∈ ws, Good w) :
    members [joinComma ws] = ws := by
  cases ws with
  | nil => simp [members, joinComma, splitComma, trim]
  | cons w vs =>
    simp only [members, List.map_cons, List.map_nil, List.flatten_cons, List.flatten_nil,
      List.append_nil]
    rw [splitComma_joinComma hg]
    simp only [List.map_cons, List.map_map]
    have : (vs.map (trim ∘ (' ' :: ·))) = vs := by
      rw [List.map_congr_left (g := id)]
      · simp
      · intro x hx
        simp [trim_ows_cons, (hg x (by simp [hx])).2.2]
    rw [this, (hg w (by simp)).2.2]
    rw [List.filter_eq_self.mpr]
    intro x hx
    simp only [List.mem_cons] at hx
    rcases hx with rfl | hx
    · simpa using (hg x (by simp)).1
    · simpa using (hg x (by simp [hx])).1

/-! ## Lemmas: durations and directives -/

theorem digitChar_spec : ∀ d, d < 10 → isDigit (digitChar d) = true ∧ (digitChar d).toNat - 48 = d := by
  decide

theorem digitsValue_append (l : List Char) (c : Char) :
    digitsValue (l ++ [c]) = digitsValue l * 10 + (c.toNat - 48) := by
  simp [digitsValue, List.foldl_append]

theorem natDigits_spec (n : Nat) :
    natDigits n ≠ [] ∧ (natDigits n).all isDigit = true ∧ digitsValue (natDigits n) = n := by
  induction n using Nat.strongRecOn with
  | ind n ih =>
    rw [natDigits]
    split
    · rename_i h
      have := digitChar_spec n h
      simp [digitsValue, this.1, this.2]
    · rename_i h
      have ⟨_, h2, h3⟩ := ih (n / 10) (by omega)
      have hd := digitChar_spec (n % 10) (Nat.mod_lt _ (by omega))
      refine ⟨by simp, ?_, ?_⟩
      · simp [h2, hd.1]
      · rw [digitsValue_append, h3, hd.2]; omega

theorem parseSeconds_natDigits {n : Nat} (h : n ≤ U64_MAX) : parseSeconds (natDigits n) = some n := by
  have ⟨h1, h2, h3⟩ := natDigits_spec n
  simp [parseSeconds, h1, h2, h3, h]

theorem natDigits_chars {n : Nat} {c : Char} (h : c ∈ natDigits n) :
    c ≠ ',' ∧ c ≠ '=' ∧ isOws c = false := by
  have h2 := (natDigits_spec n).2.1
  rw [List.all_eq_true] at h2
  have hc := h2 c h
  refine ⟨?_, ?_, ?_⟩
  · rintro rfl; revert hc; decide
  · rintro rfl; revert hc; decide
  · cases ho : isOws c
    · rfl
    · simp [isOws] at ho
      rcases ho with rfl | rfl <;> revert hc <;> decide

/-- A directive whose duration, if it has one, fits a `u64`. -/
def Directive.Bounded : Directive → Prop
  | .MaxAge n | .SMaxAge n | .StaleWhileRevalidate n | .StaleIfError n => n ≤ U64_MAX
  | _ => True

theorem splitEq_name_eq (name rest : List Char) (h : ∀ c ∈ name, c ≠ '=') :
    splitEq (name ++ '=' :: rest) = (name, some rest) := by
  induction name with
  | nil => simp [splitEq]
  | cons x xs ih =>
    have hx : x ≠ '=' := h x (by simp)
    simp [splitEq, hx, ih (fun c hc => h c (by simp [hc]))]

theorem parseDirective_render : ∀ d : Directive, d.Bounded →
    parseDirective (renderDirective d) = some d := by
  intro d hb
  cases d <;> simp only [renderDirective, Directive.Bounded] at hb ⊢
  all_goals first
    | (simp only [parseDirective]; decide)
    | (rename_i n
       simp only [parseDirective]
       rw [splitEq_name_eq _ _ (by decide)]
       simp [lower, parseSeconds_natDigits hb, nMaxAge, nSMaxAge, nStaleWhileRevalidate,
         nStaleIfError])

theorem renderDirective_good (d : Directive) : Good (renderDirective d) := by
  have name : ∀ name : List Char, name ≠ [] → (∀ c ∈ name, c ≠ ',' ∧ isOws c = false) →
      ∀ n, Good (name ++ '=' :: natDigits n) := by
    intro name hne hname n
    have hall : ∀ c ∈ name ++ '=' :: natDigits n, c ≠ ',' ∧ isOws c = false := by
      intro c hc
      simp only [List.mem_append, List.mem_cons] at hc
      rcases hc with hc | rfl | hc
      · exact hname c hc
      · decide
      · exact ⟨(natDigits_chars hc).1, (natDigits_chars hc).2.2⟩
    exact ⟨by simp, fun c hc => (hall c hc).1, by
      have hd : ∀ l : List Char, (∀ c ∈ l, isOws c = false) → l.dropWhile isOws = l := by
        intro l hl
        cases l with
        | nil => rfl
        | cons x xs => simp [List.dropWhile, hl x (by simp)]
      unfold trim
      rw [hd _ (fun c hc => (hall c hc).2), hd _ (fun c hc => (hall c (List.mem_reverse.mp hc)).2),
        List.reverse_reverse]⟩
  have flag : ∀ w : List Char, w ≠ [] → (∀ c ∈ w, c ≠ ',' ∧ isOws c = false) → Good w := by
    intro w hne hw
    refine ⟨hne, fun c hc => (hw c hc).1, ?_⟩
    have hd : ∀ l : List Char, (∀ c ∈ l, isOws c = false) → l.dropWhile isOws = l := by
      intro l hl
      cases l with
      | nil => rfl
      | cons x xs => simp [List.dropWhile, hl x (by simp)]
    unfold trim
    rw [hd _ (fun c hc => (hw c hc).2), hd _ (fun c hc => (hw c (List.mem_reverse.mp hc)).2),
      List.reverse_reverse]
  cases d <;> simp only [renderDirective]
  all_goals first
    | exact flag _ (by decide) (by decide)
    | exact name _ (by decide) (by decide) _

/-- `render` parses back to exactly the directives it wrote. -/
theorem parseDirectives_render (c : CacheControl) (hb : ∀ d ∈ toDirectives c, d.Bounded) :
    parseDirectives [render c] = toDirectives c := by
  unfold parseDirectives render
  rw [members_joinComma (by
    intro w hw
    obtain ⟨d, -, rfl⟩ := List.mem_map.mp hw
    exact renderDirective_good d)]
  rw [List.filterMap_map]
  have : ∀ l : List Directive, (∀ d ∈ l, d.Bounded) →
      l.filterMap (parseDirective ∘ renderDirective) = l := by
    intro l hl
    induction l with
    | nil => rfl
    | cons d ds ih =>
      simp only [List.filterMap_cons, Function.comp, parseDirective_render d (hl d (by simp))]
      rw [ih (fun x hx => hl x (by simp [hx]))]
  exact this _ hb

/-! ## Lemmas: the merge -/

/-- Every duration in `c` fits a `u64`. -/
def CacheControl.Bounded (c : CacheControl) : Prop :=
  (∀ n, c.max_age = some n → n ≤ U64_MAX) ∧ (∀ n, c.s_maxage = some n → n ≤ U64_MAX) ∧
  (∀ n, c.stale_while_revalidate = some n → n ≤ U64_MAX) ∧
  (∀ n, c.stale_if_error = some n → n ≤ U64_MAX)

theorem parseSeconds_le {v : List Char} {n : Nat} (h : parseSeconds v = some n) : n ≤ U64_MAX := by
  unfold parseSeconds at h
  split at h
  · rename_i hc; cases h; exact hc.2.2
  · cases h

theorem parseDirective_bounded {m : List Char} {d : Directive} (h : parseDirective m = some d) :
    d.Bounded := by
  unfold parseDirective at h
  cases hv : (splitEq m).2 with
  | none =>
    simp only [hv] at h
    repeat' split at h
    all_goals (cases h <;> exact True.intro)
  | some v =>
    simp only [hv] at h
    repeat' split at h
    all_goals first
      | cases h
      | (obtain ⟨n, hn, rfl⟩ := Option.map_eq_some_iff.mp h; exact parseSeconds_le hn)

theorem parseDirectives_bounded {lines : List (List Char)} {d : Directive}
    (h : d ∈ parseDirectives lines) : d.Bounded := by
  unfold parseDirectives at h
  obtain ⟨m, -, hm⟩ := List.mem_filterMap.mp h
  exact parseDirective_bounded hm

theorem minSeconds_le {a : Option Nat} {b n : Nat} (ha : ∀ x, a = some x → x ≤ U64_MAX)
    (hb : b ≤ U64_MAX) (h : minSeconds a b = some n) : n ≤ U64_MAX := by
  unfold minSeconds at h
  cases a with
  | none => simp at h; omega
  | some x => have := ha x rfl; simp at h; omega

theorem with_bounded {c : CacheControl} {d : Directive} (hc : c.Bounded) (hd : d.Bounded) :
    (c.with d).Bounded := by
  obtain ⟨h1, h2, h3, h4⟩ := hc
  cases d <;> simp only [CacheControl.with, Directive.Bounded] at hd ⊢ <;>
    first
    | exact ⟨h1, h2, h3, h4⟩
    | exact ⟨fun n h => minSeconds_le h1 hd h, h2, h3, h4⟩
    | exact ⟨h1, fun n h => minSeconds_le h2 hd h, h3, h4⟩
    | exact ⟨h1, h2, fun n h => minSeconds_le h3 hd h, h4⟩
    | exact ⟨h1, h2, h3, fun n h => minSeconds_le h4 hd h⟩

theorem foldl_with_bounded : ∀ {c : CacheControl} {ds : List Directive}, c.Bounded →
    (∀ d ∈ ds, d.Bounded) → (ds.foldl CacheControl.with c).Bounded
  | _, [], hc, _ => hc
  | c, d :: ds, hc, hds => by
    simp only [List.foldl_cons]
    exact foldl_with_bounded (c := c.with d) (ds := ds) (with_bounded hc (hds d (by simp)))
      (fun x hx => hds x (by simp [hx]))

theorem tightened_bounded {c : CacheControl} (hc : c.Bounded) : c.tightened.Bounded := by
  obtain ⟨h1, h2, h3, h4⟩ := hc
  unfold CacheControl.tightened
  cases hn : c.no_store <;> cases hp : c.«private» <;>
    simp [CacheControl.Bounded, hn, hp] <;> first
    | exact ⟨h1, h2, h3, h4⟩
    | exact ⟨h1, h3, h4⟩
    | skip
  all_goals (try exact ⟨h1, h2, h3, h4⟩)
  all_goals (try exact ⟨h1, h3, h4⟩)

theorem mergePlugin_bounded (lines : List (List Char)) : (mergePlugin lines).Bounded :=
  tightened_bounded (foldl_with_bounded (by simp [CacheControl.Bounded])
    (fun _ hd => parseDirectives_bounded hd))

theorem toDirectives_bounded {c : CacheControl} (hc : c.Bounded) :
    ∀ d ∈ toDirectives c, d.Bounded := by
  obtain ⟨h1, h2, h3, h4⟩ := hc
  intro d hd
  simp only [toDirectives, List.mem_append] at hd
  repeat' rcases hd with hd | hd
  all_goals
    first
    | (split at hd <;> simp at hd; subst hd; trivial)
    | (cases hm : c.max_age <;> simp [hm] at hd; subst hd; exact h1 _ hm)
    | (cases hm : c.s_maxage <;> simp [hm] at hd; subst hd; exact h2 _ hm)
    | (cases hm : c.stale_while_revalidate <;> simp [hm] at hd; subst hd; exact h3 _ hm)
    | (cases hm : c.stale_if_error <;> simp [hm] at hd; subst hd; exact h4 _ hm)

theorem foldl_flag (get : CacheControl → Bool) (flag : Directive → Bool)
    (hw : ∀ c d, get (c.with d) = (get c || flag d)) :
    ∀ (c : CacheControl) (ds : List Directive),
      get (ds.foldl CacheControl.with c) = (get c || ds.any flag)
  | c, [] => by simp
  | c, d :: ds => by
    simp only [List.foldl_cons, foldl_flag get flag hw (c.with d) ds, hw, List.any_cons,
      Bool.or_assoc]

theorem foldl_dur (get : CacheControl → Option Nat) (sel : Directive → Option Nat)
    (hw : ∀ c d, get (c.with d) = match sel d with
      | some n => minSeconds (get c) n
      | none => get c) :
    ∀ (c : CacheControl) (ds : List Directive) (v : Nat),
      get (ds.foldl CacheControl.with c) = some v →
      (∀ a, get c = some a → v ≤ a) ∧ (∀ d ∈ ds, ∀ w, sel d = some w → v ≤ w) ∧
      (get c = some v ∨ ∃ d ∈ ds, sel d = some v)
  | c, [], v, h => by simp at h; exact ⟨fun a ha => by rw [h] at ha; cases ha; omega, by simp, .inl h⟩
  | c, d :: ds, v, h => by
    simp only [List.foldl_cons] at h
    obtain ⟨h1, h2, h3⟩ := foldl_dur get sel hw (c.with d) ds v h
    rw [hw] at h1 h3
    cases hs : sel d with
    | none =>
      simp only [hs] at h1 h3
      refine ⟨h1, ?_, ?_⟩
      · intro x hx w hw'
        simp only [List.mem_cons] at hx
        rcases hx with rfl | hx
        · rw [hs] at hw'; cases hw'
        · exact h2 x hx w hw'
      · rcases h3 with h3 | ⟨x, hx, hx'⟩
        · exact .inl h3
        · exact .inr ⟨x, by simp [hx], hx'⟩
    | some n =>
      simp only [hs, minSeconds] at h1 h3
      have hmin := h1 _ rfl
      refine ⟨?_, ?_, ?_⟩
      · intro a ha; rw [ha] at hmin; simp at hmin; omega
      · intro x hx w hw'
        simp only [List.mem_cons] at hx
        rcases hx with rfl | hx
        · rw [hs] at hw'; cases hw'
          cases hg : get c <;> rw [hg] at hmin <;> simp at hmin <;> omega
        · exact h2 x hx w hw'
      · rcases h3 with h3 | ⟨x, hx, hx'⟩
        · cases hg : get c with
          | none => rw [hg] at h3; simp at h3; exact .inr ⟨d, by simp, by rw [hs, h3]⟩
          | some a =>
            rw [hg] at h3; simp at h3
            rcases Nat.le_total a n with hle | hle
            · rw [Nat.min_eq_left hle] at h3; exact .inl (h3 ▸ rfl)
            · rw [Nat.min_eq_right hle] at h3; exact .inr ⟨d, by simp, by rw [hs, h3]⟩
        · exact .inr ⟨x, by simp [hx], hx'⟩

theorem foldl_dur_none (get : CacheControl → Option Nat) (sel : Directive → Option Nat)
    (hw : ∀ c d, get (c.with d) = match sel d with
      | some n => minSeconds (get c) n
      | none => get c) :
    ∀ (c : CacheControl) (ds : List Directive),
      get (ds.foldl CacheControl.with c) = none → get c = none ∧ ∀ d ∈ ds, sel d = none
  | c, [], h => by simpa using h
  | c, d :: ds, h => by
    simp only [List.foldl_cons] at h
    obtain ⟨h1, h2⟩ := foldl_dur_none get sel hw (c.with d) ds h
    rw [hw] at h1
    cases hs : sel d with
    | none =>
      simp only [hs] at h1
      exact ⟨h1, fun x hx => by
        simp only [List.mem_cons] at hx
        rcases hx with rfl | hx
        · exact hs
        · exact h2 x hx⟩
    | some n => simp [hs, minSeconds] at h1

/-- The flag a directive sets, by field. -/
def isPublic (d : Directive) : Bool := d == .Public
def isPrivate (d : Directive) : Bool := d == .Private
def isNoStore (d : Directive) : Bool := d == .NoStore
def maxAgeOf : Directive → Option Nat | .MaxAge n => some n | _ => none
def sMaxAgeOf : Directive → Option Nat | .SMaxAge n => some n | _ => none

theorem collect_public (ds : List Directive) : (collect ds).«public» = ds.any isPublic := by
  have := foldl_flag (·.«public») isPublic
    (by intro c d; cases d <;> simp [CacheControl.with, isPublic]) {} ds
  simpa [collect] using this

theorem collect_private (ds : List Directive) : (collect ds).«private» = ds.any isPrivate := by
  have := foldl_flag (·.«private») isPrivate
    (by intro c d; cases d <;> simp [CacheControl.with, isPrivate]) {} ds
  simpa [collect] using this

theorem collect_no_store (ds : List Directive) : (collect ds).no_store = ds.any isNoStore := by
  have := foldl_flag (·.no_store) isNoStore
    (by intro c d; cases d <;> simp [CacheControl.with, isNoStore]) {} ds
  simpa [collect] using this

theorem collect_max_age {ds : List Directive} {v : Nat} (h : (collect ds).max_age = some v) :
    (∀ w, .MaxAge w ∈ ds → v ≤ w) ∧ .MaxAge v ∈ ds := by
  obtain ⟨-, h2, h3⟩ := foldl_dur (·.max_age) maxAgeOf (by intro c d; cases d <;> rfl) {} ds v h
  refine ⟨fun w hw => h2 _ hw w rfl, ?_⟩
  rcases h3 with h3 | ⟨d, hd, hd'⟩
  · cases h3
  · cases d <;> simp [maxAgeOf] at hd'; subst hd'; exact hd

theorem collect_s_maxage {ds : List Directive} {v : Nat} (h : (collect ds).s_maxage = some v) :
    (∀ w, .SMaxAge w ∈ ds → v ≤ w) ∧ .SMaxAge v ∈ ds := by
  obtain ⟨-, h2, h3⟩ := foldl_dur (·.s_maxage) sMaxAgeOf (by intro c d; cases d <;> rfl) {} ds v h
  refine ⟨fun w hw => h2 _ hw w rfl, ?_⟩
  rcases h3 with h3 | ⟨d, hd, hd'⟩
  · cases h3
  · cases d <;> simp [sMaxAgeOf] at hd'; subst hd'; exact hd

theorem collect_max_age_none {ds : List Directive} (h : (collect ds).max_age = none) :
    ∀ w, .MaxAge w ∉ ds := by
  intro w hw
  have := (foldl_dur_none (·.max_age) maxAgeOf (by intro c d; cases d <;> rfl) {} ds h).2 _ hw
  simp [maxAgeOf] at this

theorem collect_s_maxage_none {ds : List Directive} (h : (collect ds).s_maxage = none) :
    ∀ w, .SMaxAge w ∉ ds := by
  intro w hw
  have := (foldl_dur_none (·.s_maxage) sMaxAgeOf (by intro c d; cases d <;> rfl) {} ds h).2 _ hw
  simp [sMaxAgeOf] at this

theorem any_isPublic (ds : List Directive) : ds.any isPublic = true ↔ .Public ∈ ds := by
  simp [isPublic]
theorem any_isPrivate (ds : List Directive) : ds.any isPrivate = true ↔ .Private ∈ ds := by
  simp [isPrivate]
theorem any_isNoStore (ds : List Directive) : ds.any isNoStore = true ↔ .NoStore ∈ ds := by
  simp [isNoStore]

/-! ## Lemmas: rendering and tightening -/

theorem mem_toDirectives_public (c : CacheControl) : .Public ∈ toDirectives c ↔ c.«public» = true := by
  cases c; simp [toDirectives]
theorem mem_toDirectives_private (c : CacheControl) : .Private ∈ toDirectives c ↔ c.«private» = true := by
  cases c; simp [toDirectives]
theorem mem_toDirectives_no_store (c : CacheControl) : .NoStore ∈ toDirectives c ↔ c.no_store = true := by
  cases c; simp [toDirectives]
theorem mem_toDirectives_max_age (c : CacheControl) (n : Nat) :
    .MaxAge n ∈ toDirectives c ↔ c.max_age = some n := by
  cases c; simp [toDirectives]
theorem mem_toDirectives_s_maxage (c : CacheControl) (n : Nat) :
    .SMaxAge n ∈ toDirectives c ↔ c.s_maxage = some n := by
  cases c; simp [toDirectives]
theorem mem_toDirectives_swr (c : CacheControl) (n : Nat) :
    .StaleWhileRevalidate n ∈ toDirectives c ↔ c.stale_while_revalidate = some n := by
  cases c; simp [toDirectives]
theorem mem_toDirectives_sie (c : CacheControl) (n : Nat) :
    .StaleIfError n ∈ toDirectives c ↔ c.stale_if_error = some n := by
  cases c; simp [toDirectives]

/-- A directive list with no contradicting pair: not `public` with
`private`, not `public` or `s-maxage` with `no-store`. -/
def Coherent (ds : List Directive) : Prop :=
  ¬(.Public ∈ ds ∧ .Private ∈ ds) ∧ ¬(.Public ∈ ds ∧ .NoStore ∈ ds) ∧
  ∀ n, ¬(.SMaxAge n ∈ ds ∧ .NoStore ∈ ds)

theorem tightened_coherent (c : CacheControl) : Coherent (toDirectives c.tightened) := by
  unfold Coherent
  simp only [mem_toDirectives_public, mem_toDirectives_private, mem_toDirectives_no_store,
    mem_toDirectives_s_maxage]
  unfold CacheControl.tightened
  cases c with
  | mk pu pr ns nc ma sm mr pv nt im swr sie => cases ns <;> cases pr <;> simp

theorem tightened_fields (c : CacheControl) :
    c.tightened.«private» = c.«private» ∧ c.tightened.no_store = c.no_store ∧
    c.tightened.max_age = c.max_age ∧
    (c.tightened.s_maxage = c.s_maxage ∨ c.tightened.s_maxage = none) ∧
    (c.tightened.«public» = true → c.«public» = true) := by
  unfold CacheControl.tightened
  cases c with
  | mk pu pr ns nc ma sm mr pv nt im swr sie => cases ns <;> cases pr <;> simp

theorem tightened_of_coherent {c : CacheControl}
    (h1 : ¬(c.«public» = true ∧ c.«private» = true)) (h2 : ¬(c.«public» = true ∧ c.no_store = true))
    (h3 : ¬(c.s_maxage.isSome ∧ c.no_store = true)) : c.tightened = c := by
  unfold CacheControl.tightened
  cases c with
  | mk pu pr ns nc ma sm mr pv nt im swr sie =>
    cases pu <;> cases pr <;> cases ns <;> cases sm <;> simp_all

theorem render_good_all (c : CacheControl) :
    ∀ w ∈ (toDirectives c).map renderDirective, Good w := by
  intro w hw
  obtain ⟨d, -, rfl⟩ := List.mem_map.mp hw
  exact renderDirective_good d

theorem members_render (c : CacheControl) :
    members [render c] = (toDirectives c).map renderDirective :=
  members_joinComma (render_good_all c)

theorem privateNoStore_directives : parseDirectives [render privateNoStore] = [.Private, .NoStore] := by
  rw [parseDirectives_render _ (toDirectives_bounded (by simp [CacheControl.Bounded, privateNoStore]))]
  rfl

end Trovato.EdgeCache
