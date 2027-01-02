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
    c ≠ ',' ∧ c ≠ '=' ∧ isOws c = false ∧ c ≠ '"' := by
  have h2 := (natDigits_spec n).2.1
  rw [List.all_eq_true] at h2
  have hc := h2 c h
  refine ⟨?_, ?_, ?_, ?_⟩
  · rintro rfl; revert hc; decide
  · rintro rfl; revert hc; decide
  · cases ho : isOws c
    · rfl
    · simp [isOws] at ho
      rcases ho with rfl | rfl <;> revert hc <;> decide
  · rintro rfl; revert hc; decide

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
       simp [lower, parseSeconds_natDigits hb, nPrivate, nNoCache, nMaxAge, nSMaxAge,
         nStaleWhileRevalidate, nStaleIfError])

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
      · exact ⟨(natDigits_chars hc).1, (natDigits_chars hc).2.2.1⟩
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

theorem render_good_all (c : CacheControl) :
    ∀ w ∈ (toDirectives c).map renderDirective, Good w := by
  intro w hw
  obtain ⟨d, -, rfl⟩ := List.mem_map.mp hw
  exact renderDirective_good d

theorem members_render (c : CacheControl) :
    members [render c] = (toDirectives c).map renderDirective :=
  members_joinComma (render_good_all c)

theorem splitQuoted_of_no_quote :
    ∀ {l : List Char}, (∀ c ∈ l, c ≠ '"') → splitQuoted false false l = splitComma l
  | [], _ => rfl
  | x :: xs, h => by
    have hx : x ≠ '"' := h x (by simp)
    have ih := splitQuoted_of_no_quote (l := xs) (fun c hc => h c (by simp [hc]))
    simp only [splitQuoted, splitComma, hx, ih, Bool.false_eq_true, ↓reduceIte]
    split
    · rfl
    · cases splitComma xs <;> rfl

theorem renderDirective_no_quote (d : Directive) : ∀ c ∈ renderDirective d, c ≠ '"' := by
  have name : ∀ name : List Char, (∀ c ∈ name, c ≠ '"') →
      ∀ n, ∀ c ∈ name ++ '=' :: natDigits n, c ≠ '"' := by
    intro name hname n c hc
    simp only [List.mem_append, List.mem_cons] at hc
    rcases hc with hc | rfl | hc
    · exact hname c hc
    · decide
    · exact (natDigits_chars hc).2.2.2
  cases d <;> simp only [renderDirective]
  all_goals first
    | exact name _ (by decide) _
    | decide

theorem joinComma_no_quote :
    ∀ {ws : List (List Char)}, (∀ w ∈ ws, ∀ c ∈ w, c ≠ '"') → ∀ c ∈ joinComma ws, c ≠ '"'
  | [], _ => by simp [joinComma]
  | [w], h => by simpa [joinComma] using h w (by simp)
  | w :: v :: vs, h => by
    intro c hc
    simp only [joinComma, List.mem_append, List.mem_cons] at hc
    rcases hc with hc | rfl | rfl | hc
    · exact h w (by simp) c hc
    · decide
    · decide
    · exact joinComma_no_quote (ws := v :: vs) (fun x hx => h x (by simp [hx])) c hc

/-- `render` holds no quote, so the quote aware split reads it as the plain
one does. -/
theorem ccMembers_render (c : CacheControl) :
    ccMembers [render c] = (toDirectives c).map renderDirective := by
  rw [← members_render]
  have hq : ∀ ch ∈ render c, ch ≠ '"' := by
    unfold render
    apply joinComma_no_quote
    intro w hw
    obtain ⟨d, -, rfl⟩ := List.mem_map.mp hw
    exact renderDirective_no_quote d
  simp [ccMembers, members, splitQuoted_of_no_quote hq]

/-- `render` parses back to exactly the directives it wrote. -/
theorem parseDirectives_render (c : CacheControl) (hb : ∀ d ∈ toDirectives c, d.Bounded) :
    parseDirectives [render c] = toDirectives c := by
  unfold parseDirectives
  rw [ccMembers_render, List.filterMap_map]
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
      | (obtain ⟨n, hn, rfl⟩ := Option.map_eq_some_iff.mp h; exact parseSeconds_le hn)
      | (cases h <;> exact True.intro)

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

theorem privateNoStore_directives : parseDirectives [render privateNoStore] = [.Private, .NoStore] := by
  rw [parseDirectives_render _ (toDirectives_bounded (by simp [CacheControl.Bounded, privateNoStore]))]
  rfl

/-! ## Lemmas: the layer -/

set_option linter.unusedSimpArgs false in
theorem layer_cases (i : Input) :
    (i.plugin_body = false ∧ handlerLines i ≠ [] ∧
      layer i = { cache_control := handlerLines i, vary := i.vary }) ∨
    (i.plugin_body = true ∧ handlerLines i ≠ [] ∧ privateRequired i = false ∧
      (mergePlugin (handlerLines i)).isEmpty = false ∧
      layer i = { cache_control := [render (mergePlugin (handlerLines i))],
                  vary := if (mergePlugin (handlerLines i)).sharedCacheable then mergeVary i.vary
                          else i.vary }) ∨
    ((i.plugin_body = false ∨ handlerLines i = [] ∨ privateRequired i = true ∨
        (mergePlugin (handlerLines i)).isEmpty = true) ∧
      layer i = write (decide { decisionInput i with handler_set_cache_control := false }) i [] i.vary) := by
  unfold layer decisionInput prepare
  cases hp : i.plugin_body <;> by_cases hl : handlerLines i = [] <;>
    cases hr : privateRequired i <;> cases he : (mergePlugin (handlerLines i)).isEmpty <;>
    simp [hp, hl, hr, he, decide, write]

theorem decide_unset_private (d : DecisionInput) (h : d.handler_set_cache_control = false)
    (hp : d.has_session_cookie = true ∨ d.has_authorization = true ∨
      d.method_is_get_or_head = false ∨ d.sets_cookie = true ∨ d.live = true) :
    decide d = .PrivateNoStore := by
  unfold decide DecisionInput.couldBeShared DecisionInput.requestPart DecisionInput.responsePart requestMayBeShared
  rcases hp with hp | hp | hp | hp | hp <;> simp [h, hp]

theorem decide_unset (d : DecisionInput) (h : d.handler_set_cache_control = false) :
    decide d = .Public ∨ decide d = .PrivateNoStore ∨ decide d = .Nothing := by
  unfold decide
  simp only [h]
  split <;> (try split) <;> (try split) <;> simp_all

theorem write_unset (d : Decision) (i : Input) (hd : d ≠ .LeaveAlone) :
    (write d i [] i.vary).cache_control = [] ∨
    (write d i [] i.vary).cache_control = [render privateNoStore] ∨
    (write d i [] i.vary).cache_control = [render (kernelPublic i.max_age i.s_maxage)] := by
  cases d <;> simp [write] at hd ⊢

theorem privateRequired_iff (i : Input) : privateRequired i = true ↔
    (i.has_session_cookie = true ∨ i.has_authorization = true ∨
      i.method_is_get_or_head = false ∨ i.sets_cookie = true ∨ i.live = true) := by
  unfold privateRequired
  cases i.has_session_cookie <;> cases i.has_authorization <;> cases i.method_is_get_or_head <;>
    cases i.sets_cookie <;> cases i.live <;> simp

theorem handlerLines_of_no_cookie {i : Input} (h : i.sets_cookie = false) :
    handlerLines i = i.cache_control := by
  unfold handlerLines; rw [h]

/-- The `Cache-Control` the layer leaves on a response no kernel handler
set one on: nothing, the kernel's own, or a plugin's merged. -/
theorem out_cases {i : Input} (h : fromKernelHandler i = false) :
    (layer i).cache_control = [] ∨
    (layer i).cache_control = [render privateNoStore] ∨
    (layer i).cache_control = [render (kernelPublic i.max_age i.s_maxage)] ∨
    (i.plugin_body = true ∧ privateRequired i = false ∧
      (mergePlugin (handlerLines i)).isEmpty = false ∧
      (layer i).cache_control = [render (mergePlugin (handlerLines i))]) := by
  rcases layer_cases i with ⟨hp, hl, -⟩ | ⟨hp, -, hr, he, hL⟩ | ⟨-, hL⟩
  · simp [fromKernelHandler, hp, hl] at h
  · exact .inr (.inr (.inr ⟨hp, hr, he, by rw [hL]⟩))
  · rw [hL]
    rcases decide_unset { decisionInput i with handler_set_cache_control := false } rfl with
      hd | hd | hd <;> rw [hd] <;> simp [write]

theorem kernelPublic_bounded {i : Input} (hb : i.max_age ≤ U64_MAX ∧ i.s_maxage ≤ U64_MAX) :
    (kernelPublic i.max_age i.s_maxage).Bounded := by
  obtain ⟨h1, h2⟩ := hb
  refine ⟨fun n hn => ?_, fun n hn => ?_, fun n hn => ?_, fun n hn => ?_⟩
  · simp only [kernelPublic, Option.some.injEq] at hn; exact hn ▸ h1
  · simp only [kernelPublic, Option.some.injEq] at hn; exact hn ▸ h2
  · simp [kernelPublic] at hn
  · simp [kernelPublic] at hn

theorem written_line {i : Input} (h : fromKernelHandler i = false)
    (hb : i.max_age ≤ U64_MAX ∧ i.s_maxage ≤ U64_MAX) :
    ∀ s ∈ (layer i).cache_control, ∃ c : CacheControl, s = render c ∧ c.Bounded ∧
      Coherent (toDirectives c) := by
  intro s hs
  rcases out_cases h with hc | hc | hc | ⟨-, -, -, hc⟩
  · rw [hc] at hs; exact absurd hs List.not_mem_nil
  · have hs' : s = render privateNoStore := List.mem_singleton.mp (hc ▸ hs)
    refine ⟨privateNoStore, hs', by simp [CacheControl.Bounded, privateNoStore], ?_⟩
    simp [Coherent, toDirectives, privateNoStore]
  · have hs' : s = render (kernelPublic i.max_age i.s_maxage) := List.mem_singleton.mp (hc ▸ hs)
    refine ⟨_, hs', kernelPublic_bounded hb, ?_⟩
    simp [Coherent, toDirectives, kernelPublic]
  · have hs' : s = render (mergePlugin (handlerLines i)) := List.mem_singleton.mp (hc ▸ hs)
    exact ⟨_, hs', mergePlugin_bounded _, tightened_coherent _⟩

/-! ## Lemmas: membership and normal form -/

/-- What `d ∈ toDirectives c` says about `c`'s fields. -/
def fieldOf (c : CacheControl) : Directive → Prop
  | .Public => c.«public» = true
  | .Private => c.«private» = true
  | .NoStore => c.no_store = true
  | .NoCache => c.no_cache = true
  | .MaxAge n => c.max_age = some n
  | .SMaxAge n => c.s_maxage = some n
  | .MustRevalidate => c.must_revalidate = true
  | .ProxyRevalidate => c.proxy_revalidate = true
  | .NoTransform => c.no_transform = true
  | .Immutable => c.immutable = true
  | .StaleWhileRevalidate n => c.stale_while_revalidate = some n
  | .StaleIfError n => c.stale_if_error = some n

theorem mem_toDirectives (c : CacheControl) (d : Directive) : d ∈ toDirectives c ↔ fieldOf c d := by
  cases c; cases d <;> simp [toDirectives, fieldOf]

theorem collect_flag_iff (get : CacheControl → Bool) (flag : Directive)
    (hw : ∀ c d, get (c.with d) = (get c || d == flag)) (hget : get {} = false)
    (ds : List Directive) : get (collect ds) = true ↔ flag ∈ ds := by
  have := foldl_flag get (· == flag) hw {} ds
  simp only [collect, this, hget, Bool.false_or]
  simp

theorem collect_dur_iff (get : CacheControl → Option Nat) (mk : Nat → Directive)
    (sel : Directive → Option Nat) (hsel : ∀ d n, sel d = some n ↔ d = mk n)
    (hw : ∀ c d, get (c.with d) = match sel d with
      | some n => minSeconds (get c) n
      | none => get c) (hget : get {} = none)
    (ds : List Directive) (huniq : ∀ a b, mk a ∈ ds → mk b ∈ ds → a = b) (n : Nat) :
    get (collect ds) = some n ↔ mk n ∈ ds := by
  constructor
  · intro h
    obtain ⟨-, -, h3⟩ := foldl_dur get sel hw {} ds n h
    rcases h3 with h3 | ⟨d, hd, hd'⟩
    · rw [hget] at h3; cases h3
    · rw [hsel] at hd'; subst hd'; exact hd
  · intro hn
    cases hc : get (collect ds) with
    | none =>
      have := (foldl_dur_none get sel hw {} ds hc).2 _ hn
      have h' := (hsel (mk n) n).mpr rfl
      rw [this] at h'; cases h'
    | some u =>
      obtain ⟨-, -, h3⟩ := foldl_dur get sel hw {} ds u hc
      rcases h3 with h3 | ⟨d, hd, hd'⟩
      · rw [hget] at h3; cases h3
      · rw [hsel] at hd'; subst hd'; rw [huniq u n hd hn]

/-- Each duration a directive list gives, it gives one value. -/
def Unique (ds : List Directive) : Prop :=
  (∀ a b, .MaxAge a ∈ ds → .MaxAge b ∈ ds → a = b) ∧
  (∀ a b, .SMaxAge a ∈ ds → .SMaxAge b ∈ ds → a = b) ∧
  (∀ a b, .StaleWhileRevalidate a ∈ ds → .StaleWhileRevalidate b ∈ ds → a = b) ∧
  (∀ a b, .StaleIfError a ∈ ds → .StaleIfError b ∈ ds → a = b)

theorem mem_collect_iff (ds : List Directive) (hu : Unique ds) (d : Directive) :
    d ∈ toDirectives (collect ds) ↔ d ∈ ds := by
  obtain ⟨u1, u2, u3, u4⟩ := hu
  rw [mem_toDirectives]
  cases d <;> simp only [fieldOf]
  all_goals first
    | exact collect_flag_iff _ _ (by intro c d; cases d <;> simp [CacheControl.with]) rfl ds
    | exact collect_dur_iff (·.max_age) Directive.MaxAge maxAgeOf
        (by intro d n; cases d <;> simp [maxAgeOf]) (by intro c d; cases d <;> rfl) rfl ds u1 _
    | exact collect_dur_iff (·.s_maxage) Directive.SMaxAge sMaxAgeOf
        (by intro d n; cases d <;> simp [sMaxAgeOf]) (by intro c d; cases d <;> rfl) rfl ds u2 _
    | exact collect_dur_iff (·.stale_while_revalidate) Directive.StaleWhileRevalidate
        (fun | .StaleWhileRevalidate n => some n | _ => none)
        (by intro d n; cases d <;> simp) (by intro c d; cases d <;> rfl) rfl ds u3 _
    | exact collect_dur_iff (·.stale_if_error) Directive.StaleIfError
        (fun | .StaleIfError n => some n | _ => none)
        (by intro d n; cases d <;> simp) (by intro c d; cases d <;> rfl) rfl ds u4 _

theorem with_ne_empty (c : CacheControl) (d : Directive) : c.with d ≠ {} := by
  cases c; cases d <;> simp [CacheControl.with, minSeconds]

theorem foldl_ne_empty : ∀ (c : CacheControl) (ds : List Directive), ds ≠ [] →
    ds.foldl CacheControl.with c ≠ {}
  | _, [], h => absurd rfl h
  | c, [d], _ => by simpa using with_ne_empty c d
  | c, d :: d' :: ds, _ => by
    simp only [List.foldl_cons]
    exact foldl_ne_empty (c.with d) (d' :: ds) (by simp)

theorem isEmpty_iff (c : CacheControl) : c.isEmpty = true ↔ c = {} := by
  simp [CacheControl.isEmpty]

theorem tightened_s_maxage_of {c : CacheControl} (h : c.no_store = false) :
    c.tightened.s_maxage = c.s_maxage := by
  cases c with
  | mk pu pr ns nc ma sm mr pv nt im swr sie =>
    simp at h; subst h; cases pr <;> simp [CacheControl.tightened]

/-! ## Lemmas: `Vary` -/

theorem eqIgnoreCase_iff (a b : List Char) : eqIgnoreCase a b = true ↔ lower a = lower b := by
  simp [eqIgnoreCase]

theorem members_good {lines : List (List Char)} : ∀ w ∈ members lines, Good w := by
  intro w hw
  simp only [members, List.mem_filter, List.mem_map, List.mem_flatten] at hw
  obtain ⟨⟨p, ⟨l, ⟨line, -, rfl⟩, hp⟩, rfl⟩, hne⟩ := hw
  refine ⟨by simpa using hne, fun c hc => splitComma_no_comma hp c (mem_of_mem_trim hc),
    trim_idem p⟩

theorem dedupe_sub : ∀ {acc ps : List (List Char)} {x : List Char},
    x ∈ dedupe acc ps → x ∈ acc ∨ x ∈ ps
  | acc, [], x, h => .inl h
  | acc, p :: ps, x, h => by
    simp only [dedupe] at h
    rcases dedupe_sub h with h | h
    · split at h
      · exact .inl h
      · simp only [List.mem_append, List.mem_singleton] at h
        rcases h with h | rfl
        · exact .inl h
        · exact .inr (by simp)
    · exact .inr (by simp [h])

theorem dedupe_keeps_acc : ∀ {acc ps : List (List Char)} {x : List Char},
    x ∈ acc → x ∈ dedupe acc ps
  | acc, [], x, h => h
  | acc, p :: ps, x, h => by
    simp only [dedupe]
    apply dedupe_keeps_acc
    split
    · exact h
    · simp [h]

theorem dedupe_covers : ∀ {acc ps : List (List Char)} {p : List Char},
    p ∈ ps → ∃ q ∈ dedupe acc ps, eqIgnoreCase q p = true
  | acc, [], p, h => absurd h List.not_mem_nil
  | acc, x :: ps, p, h => by
    simp only [List.mem_cons] at h
    simp only [dedupe]
    rcases h with rfl | h
    · split
      · rename_i hany
        obtain ⟨q, hq, hq'⟩ := List.any_eq_true.mp hany
        exact ⟨q, dedupe_keeps_acc hq, hq'⟩
      · exact ⟨p, dedupe_keeps_acc (by simp), by simp [eqIgnoreCase]⟩
    · exact dedupe_covers h

/-- No two members equal, ignoring ASCII case. -/
def Distinct (l : List (List Char)) : Prop := l.Pairwise (fun a b => eqIgnoreCase a b = false)

theorem dedupe_distinct : ∀ {acc ps : List (List Char)}, Distinct acc → Distinct (dedupe acc ps)
  | acc, [], h => h
  | acc, p :: ps, h => by
    simp only [dedupe]
    apply dedupe_distinct
    split
    · exact h
    · rename_i hany
      unfold Distinct
      rw [List.pairwise_append]
      refine ⟨h, by simp, ?_⟩
      intro a ha b hb
      simp only [List.mem_singleton] at hb
      subst hb
      cases he : eqIgnoreCase a b
      · rfl
      · exact absurd (List.any_eq_true.mpr ⟨a, ha, he⟩) hany

theorem countP_cookie_le : ∀ {l : List (List Char)}, Distinct l →
    l.countP (eqIgnoreCase · nCookie) ≤ 1
  | [], _ => by simp
  | x :: xs, h => by
    unfold Distinct at h
    rw [List.pairwise_cons] at h
    obtain ⟨hx, hxs⟩ := h
    rw [List.countP_cons]
    by_cases hc : eqIgnoreCase x nCookie = true
    · have : xs.countP (eqIgnoreCase · nCookie) = 0 := by
        rw [List.countP_eq_zero]
        intro y hy hy'
        have := hx y hy
        rw [eqIgnoreCase_iff] at hc hy'
        have : eqIgnoreCase x y = true := by rw [eqIgnoreCase_iff, hc, hy']
        simp_all
      simp [this, hc]
    · have := countP_cookie_le hxs
      simp [hc]; omega

theorem nCookie_good : Good nCookie := by
  refine ⟨by decide, by decide, by decide⟩

/-- `merge_vary_cookie`: every member kept (up to case), and `Cookie` exactly
once. -/
theorem mergeVary_spec (lines : List (List Char)) :
    (∀ p ∈ members lines, ∃ q ∈ members (mergeVary lines), eqIgnoreCase q p = true) ∧
    (members (mergeVary lines)).countP (eqIgnoreCase · nCookie) = 1 := by
  unfold mergeVary
  generalize hv : dedupe [] (members lines) = vs
  have hgood : ∀ w ∈ vs, Good w := by
    intro w hw
    rw [← hv] at hw
    rcases dedupe_sub hw with h | h
    · simp at h
    · exact members_good w h
  have hdist : Distinct vs := hv ▸ dedupe_distinct (by simp [Distinct])
  have hcov : ∀ p ∈ members lines, ∃ q ∈ vs, eqIgnoreCase q p = true :=
    fun p hp => hv ▸ dedupe_covers hp
  dsimp only
  split
  · rename_i hany
    rw [members_joinComma hgood]
    refine ⟨hcov, ?_⟩
    have hle := countP_cookie_le hdist
    have hpos : 0 < vs.countP (eqIgnoreCase · nCookie) := by
      rw [List.countP_pos_iff]
      obtain ⟨q, hq, hq'⟩ := List.any_eq_true.mp hany
      exact ⟨q, hq, hq'⟩
    omega
  · rename_i hany
    rw [members_joinComma (by
      intro w hw
      simp only [List.mem_append, List.mem_singleton] at hw
      rcases hw with hw | rfl
      · exact hgood w hw
      · exact nCookie_good)]
    refine ⟨fun p hp => ?_, ?_⟩
    · obtain ⟨q, hq, hq'⟩ := hcov p hp
      exact ⟨q, by simp [hq], hq'⟩
    · have : vs.countP (eqIgnoreCase · nCookie) = 0 := by
        rw [List.countP_eq_zero]
        intro y hy hy'
        exact hany (List.any_eq_true.mpr ⟨y, hy, hy'⟩)
      rw [List.countP_append, this]
      simp [eqIgnoreCase]

/-! ## The theorems -/

/-- The strictness of a directive list: `no-store` 2, else `private` 1,
else 0 (`public`, or nothing said). -/
def rank (ds : List Directive) : Nat :=
  if .NoStore ∈ ds then 2 else if .Private ∈ ds then 1 else 0

/-- Every member of the lines parses and is on the allowlist. -/
def AllParse (lines : List (List Char)) : Prop := ∀ m ∈ ccMembers lines, parseDirective m ≠ none

/-- Theorem 1, privacy: when the request carries a session cookie or
`Authorization`, its method is not GET or HEAD, or the response sets a cookie
or holds a live block,
the response carries exactly `private, no-store` (so `private` and `no-store`,
and no `public`, `s-maxage`, `stale-while-revalidate` or `stale-if-error`),
whatever the plugin sent; a kernel handler's own header is theorem 6's. -/
theorem privacy (i : Input) (h : fromKernelHandler i = false)
    (hp : i.has_session_cookie = true ∨ i.has_authorization = true ∨
      i.method_is_get_or_head = false ∨ i.sets_cookie = true ∨ i.live = true) :
    (layer i).cache_control = [render privateNoStore] ∧
    .Private ∈ parseDirectives (layer i).cache_control ∧
    .NoStore ∈ parseDirectives (layer i).cache_control ∧
    ∀ d ∈ parseDirectives (layer i).cache_control,
      d ≠ .Public ∧ (∀ n, d ≠ .SMaxAge n) ∧ (∀ n, d ≠ .StaleWhileRevalidate n) ∧
      (∀ n, d ≠ .StaleIfError n) := by
  have hcc : (layer i).cache_control = [render privateNoStore] := by
    rcases layer_cases i with ⟨hk, hl, -⟩ | ⟨-, -, hr, -, -⟩ | ⟨-, hL⟩
    · simp [fromKernelHandler, hk, hl] at h
    · rw [(privateRequired_iff i).mpr hp] at hr; cases hr
    · rw [hL, decide_unset_private _ rfl hp]; rfl
  refine ⟨hcc, ?_⟩
  rw [hcc, privateNoStore_directives]
  refine ⟨by simp, by simp, ?_⟩
  intro d hd
  simp only [List.mem_cons, List.not_mem_nil, or_false] at hd
  rcases hd with rfl | rfl <;> simp

/-- Theorem 2, only tighten: for every plugin header and every request, the
output is at least as strict as the plugin's header (no-store over private
over public), and every `max-age` or `s-maxage` it carries is at most each
the plugin gave. -/
theorem only_tightens (i : Input) (hp : i.plugin_body = true) (hl : i.cache_control ≠ []) :
    rank (parseDirectives i.cache_control) ≤ rank (parseDirectives (layer i).cache_control) ∧
    (∀ v w, .MaxAge v ∈ parseDirectives (layer i).cache_control →
      .MaxAge w ∈ parseDirectives i.cache_control → v ≤ w) ∧
    (∀ v w, .SMaxAge v ∈ parseDirectives (layer i).cache_control →
      .SMaxAge w ∈ parseDirectives i.cache_control → v ≤ w) := by
  have hk : fromKernelHandler i = false := by simp [fromKernelHandler, hp]
  have rank_le : ∀ ds, rank ds ≤ 2 := by intro ds; unfold rank; split <;> (try split) <;> omega
  cases hr : privateRequired i
  · -- Not private: the plugin's own header, merged.
    have hsc : i.sets_cookie = false := by
      cases hs : i.sets_cookie
      · rfl
      · have := (privateRequired_iff i).mpr (.inr (.inr (.inr (.inl hs)))); rw [hr] at this; cases this
    have hH := handlerLines_of_no_cookie hsc
    generalize hds : parseDirectives i.cache_control = ds
    have hm : mergePlugin (handlerLines i) = (collect ds).tightened := by
      rw [hH, mergePlugin, hds]
    obtain ⟨t1, t2, t3, t4, -⟩ := tightened_fields (collect ds)
    rcases layer_cases i with ⟨hk', -, -⟩ | ⟨-, -, -, -, hL⟩ | ⟨hor, hL⟩
    · rw [hp] at hk'; cases hk'
    · rw [hL]
      simp only
      rw [parseDirectives_render _ (toDirectives_bounded (mergePlugin_bounded _)), hm]
      refine ⟨?_, ?_, ?_⟩
      · unfold rank
        simp only [mem_toDirectives_no_store, mem_toDirectives_private, t1, t2,
          collect_no_store, collect_private, any_isNoStore, any_isPrivate]
        exact Nat.le_refl _
      · intro v w hv hw
        rw [mem_toDirectives_max_age, t3] at hv
        exact (collect_max_age hv).1 w hw
      · intro v w hv hw
        rw [mem_toDirectives_s_maxage] at hv
        rcases t4 with t4 | t4 <;> rw [t4] at hv
        · exact (collect_s_maxage hv).1 w hw
        · cases hv
    · -- Nothing of the plugin's parsed: the kernel decides as if it sent none.
      have he : (mergePlugin (handlerLines i)).isEmpty = true := by
        rcases hor with h1 | h1 | h1 | h1
        · rw [hp] at h1; cases h1
        · rw [hH] at h1; exact absurd h1 hl
        · rw [hr] at h1; cases h1
        · exact h1
      rw [hm, isEmpty_iff] at he
      have hns : (collect ds).no_store = false := by
        rw [← t2, he]
      have hpr : (collect ds).«private» = false := by
        rw [← t1, he]
      have hma : (collect ds).max_age = none := by
        rw [← t3, he]
      have hsm : (collect ds).s_maxage = none := by
        rw [← tightened_s_maxage_of hns, he]
      have r0 : rank ds = 0 := by
        unfold rank
        rw [collect_no_store, ← Bool.not_eq_true, any_isNoStore] at hns
        rw [collect_private, ← Bool.not_eq_true, any_isPrivate] at hpr
        simp [hns, hpr]
      refine ⟨by rw [r0]; exact Nat.zero_le _, ?_, ?_⟩
      · intro v w _ hw; exact absurd hw (collect_max_age_none hma w)
      · intro v w _ hw; exact absurd hw (collect_s_maxage_none hsm w)
  · -- Private: exactly `private, no-store`.
    obtain ⟨hcc, -, -, hnone⟩ := privacy i hk ((privateRequired_iff i).mp hr)
    rw [hcc, privateNoStore_directives]
    refine ⟨?_, ?_, ?_⟩
    · have : rank [.Private, .NoStore] = 2 := by decide
      rw [this]; exact rank_le _
    · intro v w hv; simp at hv
    · intro v w hv; simp at hv

/-- Theorem 3, coherence: a response this layer sets `Cache-Control` on
carries at most one such header; it parses back to exactly the directives
written, and they hold no contradicting pair. -/
theorem coherence (i : Input) (h : fromKernelHandler i = false)
    (hb : i.max_age ≤ U64_MAX ∧ i.s_maxage ≤ U64_MAX) :
    (layer i).cache_control.length ≤ 1 ∧
    ∀ s ∈ (layer i).cache_control, ∃ c : CacheControl,
      s = render c ∧ parseDirectives [s] = toDirectives c ∧ Coherent (parseDirectives [s]) := by
  refine ⟨?_, ?_⟩
  · rcases out_cases h with hc | hc | hc | ⟨-, -, -, hc⟩ <;> rw [hc] <;> simp
  · intro s hs
    obtain ⟨c, rfl, hcb, hcoh⟩ := written_line h hb s hs
    have := parseDirectives_render c (toDirectives_bounded hcb)
    exact ⟨c, rfl, this, this ▸ hcoh⟩

/-- Theorem 4, preservation: an anonymous, cookie free GET or HEAD of a page
with no live block whose
plugin header parses, is on the allowlist and is already coherent (no
contradicting pair, no duration given two values) keeps exactly the
plugin's directives. -/
theorem preservation (i : Input) (hp : i.plugin_body = true)
    (hanon : i.has_session_cookie = false ∧ i.has_authorization = false ∧
      i.method_is_get_or_head = true ∧ i.sets_cookie = false ∧ i.live = false)
    (_hparse : AllParse i.cache_control) (hne : parseDirectives i.cache_control ≠ [])
    (hcoh : Coherent (parseDirectives i.cache_control))
    (huniq : Unique (parseDirectives i.cache_control)) :
    ∃ c : CacheControl, (layer i).cache_control = [render c] ∧
      ∀ d, d ∈ parseDirectives (layer i).cache_control ↔ d ∈ parseDirectives i.cache_control := by
  obtain ⟨h1, h2, h3, h4, h5⟩ := hanon
  have hr : privateRequired i = false := by simp [privateRequired, h1, h2, h3, h4, h5]
  have hH := handlerLines_of_no_cookie h4
  generalize hds : parseDirectives i.cache_control = ds at hne hcoh huniq ⊢
  have hm : mergePlugin (handlerLines i) = collect ds := by
    rw [hH, mergePlugin, hds]
    obtain ⟨c1, c2, c3⟩ := hcoh
    apply tightened_of_coherent
    · rw [collect_public, collect_private, any_isPublic, any_isPrivate]; exact c1
    · rw [collect_public, collect_no_store, any_isPublic, any_isNoStore]; exact c2
    · intro ⟨hs, hn⟩
      obtain ⟨n, hn'⟩ := Option.isSome_iff_exists.mp hs
      rw [collect_no_store, any_isNoStore] at hn
      exact c3 n ⟨(collect_s_maxage hn').2, hn⟩
  have hne' : (mergePlugin (handlerLines i)).isEmpty = false := by
    rw [hm]
    cases he : (collect ds).isEmpty
    · rfl
    · rw [isEmpty_iff] at he; exact absurd he (foldl_ne_empty _ _ hne)
  rcases layer_cases i with ⟨hk', -, -⟩ | ⟨-, -, -, -, hL⟩ | ⟨hor, -⟩
  · rw [hp] at hk'; cases hk'
  · refine ⟨_, by rw [hL], ?_⟩
    intro d
    rw [hL]
    simp only
    rw [parseDirectives_render _ (toDirectives_bounded (mergePlugin_bounded _)), hm]
    exact mem_collect_iff ds huniq d
  · exfalso
    have hl : handlerLines i ≠ [] := by
      intro hl
      rw [hH] at hl
      rw [hl] at hds
      exact hne (by rw [← hds]; rfl)
    rcases hor with h | h | h | h
    · rw [hp] at h; cases h
    · exact hl h
    · rw [hr] at h; cases h
    · rw [hne'] at h; cases h

/-- Theorem 5, malformed input: a member that fails to parse or is not on the
allowlist never appears in a `Cache-Control` this layer writes. -/
theorem malformed_dropped (i : Input) (h : fromKernelHandler i = false)
    (hb : i.max_age ≤ U64_MAX ∧ i.s_maxage ≤ U64_MAX) (m : List Char)
    (hm : parseDirective m = none) : m ∉ ccMembers (layer i).cache_control := by
  intro hin
  have key : ∀ c : CacheControl, c.Bounded → m ∈ ccMembers [render c] → False := by
    intro c hc hmem
    rw [ccMembers_render] at hmem
    obtain ⟨d, hd, rfl⟩ := List.mem_map.mp hmem
    rw [parseDirective_render d (toDirectives_bounded hc d hd)] at hm
    cases hm
  rcases out_cases h with hc | hc | hc | ⟨-, -, -, hc⟩ <;> rw [hc] at hin
  · simp [ccMembers] at hin
  · exact key _ (by simp [CacheControl.Bounded, privateNoStore]) hin
  · exact key _ (kernelPublic_bounded hb) hin
  · exact key _ (mergePlugin_bounded _) hin

/-- Theorem 6, kernel handlers unchanged: a response whose `Cache-Control`
came from a kernel handler leaves with exactly that header (its
`CacheControlIfSetsCookie` swap included, as before) and its `Vary` as set. -/
theorem kernel_handler_unchanged (i : Input) (hk : i.plugin_body = false)
    (hl : handlerLines i ≠ []) :
    layer i = { cache_control := handlerLines i, vary := i.vary } := by
  rcases layer_cases i with ⟨-, -, hL⟩ | ⟨hp, -⟩ | ⟨-, hL⟩
  · exact hL
  · rw [hk] at hp; cases hp
  · unfold layer at hL ⊢
    unfold decisionInput prepare
    simp [hk, hl, decide, write]

/-- Theorem 6, `Vary`: on every response, `Vary` is left as it was, or keeps
every dimension it held (ignoring ASCII case) and carries `Cookie` exactly
once. -/
theorem vary_kept (i : Input) :
    (layer i).vary = i.vary ∨
    ((∀ p ∈ members i.vary, ∃ q ∈ members (layer i).vary, eqIgnoreCase q p = true) ∧
      (members (layer i).vary).countP (eqIgnoreCase · nCookie) = 1) := by
  have hv : (layer i).vary = i.vary ∨ (layer i).vary = mergeVary i.vary := by
    rcases layer_cases i with ⟨-, -, hL⟩ | ⟨-, -, -, -, hL⟩ | ⟨-, hL⟩ <;> rw [hL]
    · exact .inl rfl
    · split <;> simp
    · rcases decide_unset { decisionInput i with handler_set_cache_control := false } rfl with
        hd | hd | hd <;> rw [hd] <;> simp [write]
  rcases hv with hv | hv
  · exact .inl hv
  · rw [hv]; exact .inr (mergeVary_spec i.vary)

end Trovato.EdgeCache
