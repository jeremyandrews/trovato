import Trovato.StagePublishTheorems

/-!
# References of a stage publish

Two theorems about the state a publish writes to: every step finds what it
refers to already there, and no reference on Live dangles afterwards that did
not before. Both hold of any database the snapshot was read from (`Reads`) that
keeps the menu rules (`MenuRules`), one of which the trigger
`item_menu_link_stage` enforces for every writer, and the other the menu lock.
-/

namespace Trovato.StagePublish

/-! ## The state a publish starts from -/

/-- Item `x` is on Live. -/
def ItemLive (db : Db) (x : Uuid) : Prop := (db.item x).map (·.stage) = some LIVE_STAGE_ID

/-- Alias `a` is on Live. -/
def AliasLive (db : Db) (a : Uuid) : Prop := (db.alias a).map (·.stage) = some LIVE_STAGE_ID

/-- Menu link `l` is on Live. -/
def LinkLive (db : Db) (l : Uuid) : Prop := (db.link l).map (·.stage) = some LIVE_STAGE_ID

/-- `path` names no item, or one on Live. -/
def PathLive (db : Db) (path : String) : Prop := ∀ x, item_of_path path = some x → ItemLive db x

/-- Menu link `i` hangs under `p`. -/
def Up (t : Uuid → Option LinkRow) (i p : Uuid) : Prop := ∃ row, t i = some row ∧ row.parent = some p

/-- The two rules every writer of a menu link keeps: a link's parent is on Live
or on the link's own stage, and no link is above itself. The first is
enforced by the deferred constraint trigger `item_menu_link_stage`
(`crates/kernel/migrations/20270102083923_incompatible_menu_links_into_items_checks.sql`),
the second by the kernel, whose every write of a link checks the tree while it
holds the lock on the menu (`crates/kernel/src/models/menu_link_store.rs`,
`crates/kernel/src/content/menu_tree.rs`): a menu link is an item, and a write
to `item` past the kernel can store a loop. Both are
checked first, with an answer a person can act on, by `may_hang_under`
(`crates/kernel/src/models/menu_link.rs`) and `validate_menu_link_parents`
(config import). -/
structure MenuRules (t : Uuid → Option LinkRow) : Prop where
  parent : ∀ i row p, t i = some row → row.parent = some p →
    ∃ q, t p = some q ∧ (q.stage = LIVE_STAGE_ID ∨ q.stage = row.stage)
  noLoop : ∀ i, ¬ Relation.TransGen (Up t) i i

/-- The snapshot is a faithful reading of the database, as `load_snapshot` and
`load_live` (`crates/kernel/src/stage/execute.rs`) make it under their locks:
what it says of a row is so, and it holds every row of the stage, every Live
alias of an item the stage deletes, every Live menu link to such an item or
through an alias of one, and the row of every recorded alias deletion it
names. -/
structure Reads (db : Db) (s : PublishSnapshot) : Prop where
  notLive : s.stage_id ≠ LIVE_STAGE_ID
  items : ∀ i ∈ s.items, (db.item i.id).map (·.stage) = some s.stage_id
  liveItems : ∀ i ∈ s.live.items, ItemLive db i.id
  aliases : ∀ a ∈ s.aliases, db.alias a.id = some ⟨s.stage_id, a.tenant, a.alias, a.source⟩
  allAliases : ∀ id row, db.alias id = some row → row.stage = s.stage_id → ∃ a ∈ s.aliases, a.id = id
  links : ∀ l ∈ s.menu_links, db.link l.id = some ⟨s.stage_id, l.tenant, l.path, l.parent⟩
  allLinks : ∀ id row, db.link id = some row → row.stage = s.stage_id → ∃ l ∈ s.menu_links, l.id = id
  parents : ∀ p ∈ s.parents, ∃ row, db.link p.id = some row ∧ row.parent = p.parent
    ∧ (p.live = true → row.stage = LIVE_STAGE_ID)
  liveAliases : ∀ a ∈ s.live.aliases,
    db.alias a.id = some ⟨LIVE_STAGE_ID, a.tenant, a.alias, a.source⟩
  allLiveAliases : ∀ id row x, db.alias id = some row → row.stage = LIVE_STAGE_ID →
    item_of_path row.source = some x → x ∈ item_deletions s → ∃ a ∈ s.live.aliases, a.id = id
  liveLinks : ∀ l ∈ s.live.menu_links, ∃ row, db.link l.id = some row ∧ row.stage = LIVE_STAGE_ID
    ∧ row.path = l.path ∧ row.tenant = l.tenant
  allLiveLinks : ∀ id row, db.link id = some row → row.stage = LIVE_STAGE_ID →
    ((∃ x, item_of_path row.path = some x ∧ x ∈ item_deletions s)
      ∨ ∃ a ∈ s.live.aliases, a.alias = row.path) → ∃ l ∈ s.live.menu_links, l.id = id
  liveRows : ∀ r ∈ s.live.rows, r.entity_type = URL_ALIAS → ∃ row, db.alias r.id = some row
    ∧ row.stage = LIVE_STAGE_ID ∧ row.alias = r.label ∧ row.tenant = r.tenant

/-! ## Stages through a run of steps -/

/-- What a step does to the stage of the row that `mv` moves and `dl` deletes. -/
def eff (src : Uuid) (mv dl : PublishStep) (o : Option Uuid) (st : PublishStep) : Option Uuid :=
  if st = dl then none else if st = mv then o.map (liveIf src) else o

theorem liveIf_live (src : Uuid) : liveIf src LIVE_STAGE_ID = LIVE_STAGE_ID := by
  unfold liveIf; split <;> rfl

theorem liveIf_src (src : Uuid) : liveIf src src = LIVE_STAGE_ID := by simp [liveIf]

theorem eff_keep {src : Uuid} {mv dl : PublishStep} : ∀ {steps : List PublishStep}, dl ∉ steps →
    steps.foldl (eff src mv dl) (some LIVE_STAGE_ID) = some LIVE_STAGE_ID
  | [], _ => rfl
  | st :: rest, h => by
    simp only [List.mem_cons, not_or] at h
    have : eff src mv dl (some LIVE_STAGE_ID) st = some LIVE_STAGE_ID := by
      unfold eff; rw [ite_eq_right (fun e => h.1 e.symm)]; split
      · simp [liveIf_live]
      · rfl
    rw [List.foldl_cons, this]; exact eff_keep h.2

theorem eff_moved {src : Uuid} {mv dl : PublishStep} : ∀ {steps : List PublishStep}, dl ∉ steps →
    mv ∈ steps → steps.foldl (eff src mv dl) (some src) = some LIVE_STAGE_ID
  | [], _, h => by cases h
  | st :: rest, hd, hm => by
    simp only [List.mem_cons, not_or] at hd
    rw [List.foldl_cons]
    by_cases he : st = mv
    · have : eff src mv dl (some src) st = some LIVE_STAGE_ID := by
        unfold eff; rw [ite_eq_right (fun e => hd.1 e.symm), ite_eq_left he]; simp [liveIf_src]
      rw [this]; exact eff_keep hd.2
    · have : eff src mv dl (some src) st = some src := by
        unfold eff; rw [ite_eq_right (fun e => hd.1 e.symm), ite_eq_right he]
      rw [this]
      exact eff_moved hd.2 ((List.mem_cons.mp hm).resolve_left fun e => he e.symm)

theorem eff_none {src : Uuid} {mv dl : PublishStep} : ∀ {steps : List PublishStep},
    steps.foldl (eff src mv dl) none = none
  | [] => rfl
  | st :: rest => by
    have : eff src mv dl none st = none := by
      unfold eff; repeat' split
      all_goals rfl
    rw [List.foldl_cons, this]; exact eff_none

theorem eff_after {src : Uuid} {mv dl : PublishStep} : ∀ {steps : List PublishStep} {o : Option Uuid}
    {t : Uuid}, steps.foldl (eff src mv dl) o = some t →
    dl ∉ steps ∧ ((o = some t ∧ (mv ∈ steps → t = LIVE_STAGE_ID ∨ t ≠ src))
      ∨ (o = some src ∧ mv ∈ steps ∧ t = LIVE_STAGE_ID))
  | [], o, t, h => ⟨by simp, .inl ⟨h, by simp⟩⟩
  | st :: rest, o, t, h => by
    rw [List.foldl_cons] at h
    by_cases hd : st = dl
    · have : eff src mv dl o st = none := by unfold eff; rw [ite_eq_left hd]
      rw [this, eff_none] at h; cases h
    · obtain ⟨h1, h2⟩ := eff_after h
      refine ⟨by simp only [List.mem_cons, not_or]; exact ⟨fun e => hd e.symm, h1⟩, ?_⟩
      by_cases hm : st = mv
      · have he : eff src mv dl o st = o.map (liveIf src) := by
          unfold eff; rw [ite_eq_right hd, ite_eq_left hm]
        rw [he] at h2
        cases o with
        | none => rcases h2 with ⟨h2, _⟩ | ⟨h2, _⟩ <;> cases h2
        | some u =>
          simp only [Option.map_some, Option.some.injEq] at h2 ⊢
          by_cases hu : u = src
          · subst hu
            rw [liveIf_src] at h2
            rcases h2 with ⟨h2, _⟩ | ⟨h2, _, h3⟩
            · exact .inr ⟨rfl, by simp [hm], h2.symm⟩
            · exact .inr ⟨rfl, by simp [hm], h3⟩
          · have hl : liveIf src u = u := by simp [liveIf, hu]
            rw [hl] at h2
            rcases h2 with ⟨h2, _⟩ | ⟨h2, _⟩
            · exact .inl ⟨h2, fun _ => .inr (h2 ▸ hu)⟩
            · exact absurd h2 hu
      · have he : eff src mv dl o st = o := by
          unfold eff; rw [ite_eq_right hd, ite_eq_right hm]
        rw [he] at h2
        have hmem : mv ∈ st :: rest ↔ mv ∈ rest := by
          simp only [List.mem_cons]; exact ⟨fun h => h.resolve_left fun e => hm e.symm, .inr⟩
        rw [hmem]; exact h2

section Tables
variable (src : Uuid)

theorem item_stage (x : Uuid) : ∀ (steps : List PublishStep) (db : Db),
    ((apply src db steps).item x).map (·.stage)
      = steps.foldl (eff src (.MoveItem x) (.DeleteItem x)) ((db.item x).map (·.stage))
  | [], _ => rfl
  | st :: rest, db => by
    rw [List.foldl_cons, apply, List.foldl_cons, ← apply, item_stage x rest]
    congr 1
    cases st with
    | MoveItem id =>
      simp only [applyStep, eff, put, reduceCtorEq, ite_false, PublishStep.MoveItem.injEq]
      by_cases h : x = id
      · subst h; cases db.item x <;> simp
      · have h' : id ≠ x := fun e => h e.symm
        simp [h, h']
    | DeleteItem id =>
      simp only [applyStep, eff, put, reduceCtorEq, ite_false, PublishStep.DeleteItem.injEq]
      by_cases h : x = id
      · subst h; simp
      · have h' : id ≠ x := fun e => h e.symm
        simp [h, h']
    | PublishRevision id rev =>
      simp only [applyStep, eff, put, reduceCtorEq, ite_false]
      by_cases h : x = id
      · subst h; cases db.item x <;> simp
      · simp [h]
    | _ => rfl

theorem alias_stage (x : Uuid) : ∀ (steps : List PublishStep) (db : Db),
    ((apply src db steps).alias x).map (·.stage)
      = steps.foldl (eff src (.MoveAlias x) (.DeleteAlias x)) ((db.alias x).map (·.stage))
  | [], _ => rfl
  | st :: rest, db => by
    rw [List.foldl_cons, apply, List.foldl_cons, ← apply, alias_stage x rest]
    congr 1
    cases st with
    | MoveAlias id =>
      simp only [applyStep, eff, put, reduceCtorEq, ite_false, PublishStep.MoveAlias.injEq]
      by_cases h : x = id
      · subst h; cases db.alias x <;> simp
      · have h' : id ≠ x := fun e => h e.symm
        simp [h, h']
    | DeleteAlias id =>
      simp only [applyStep, eff, put, reduceCtorEq, ite_false, PublishStep.DeleteAlias.injEq]
      by_cases h : x = id
      · subst h; simp
      · have h' : id ≠ x := fun e => h e.symm
        simp [h, h']
    | _ => rfl

theorem link_stage (x : Uuid) : ∀ (steps : List PublishStep) (db : Db),
    ((apply src db steps).link x).map (·.stage)
      = steps.foldl (eff src (.MoveMenuLink x) (.DeleteMenuLink x)) ((db.link x).map (·.stage))
  | [], _ => rfl
  | st :: rest, db => by
    rw [List.foldl_cons, apply, List.foldl_cons, ← apply, link_stage x rest]
    congr 1
    cases st with
    | MoveMenuLink id =>
      simp only [applyStep, eff, put, reduceCtorEq, ite_false, PublishStep.MoveMenuLink.injEq]
      by_cases h : x = id
      · subst h; cases db.link x <;> simp
      · have h' : id ≠ x := fun e => h e.symm
        simp [h, h']
    | DeleteMenuLink id =>
      simp only [applyStep, eff, reduceCtorEq, ite_false, PublishStep.DeleteMenuLink.injEq]
      by_cases h : x = id
      · subst h; simp
      · have h' : id ≠ x := fun e => h e.symm
        cases db.link x <;> simp [h, h']
    | _ => rfl

/-- A step changes no column of an alias but its stage. -/
theorem alias_columns (x : Uuid) : ∀ (steps : List PublishStep) (db : Db) (r : AliasRow),
    (apply src db steps).alias x = some r →
    ∃ q, db.alias x = some q ∧ q.alias = r.alias ∧ q.source = r.source ∧ q.tenant = r.tenant
  | [], _, r, h => ⟨r, h, rfl, rfl, rfl⟩
  | st :: rest, db, r, h => by
    rw [apply, List.foldl_cons, ← apply] at h
    obtain ⟨q, hq, h1, h2, h3⟩ := alias_columns x rest _ r h
    cases st <;> simp only [applyStep, put] at hq <;> try exact ⟨q, hq, h1, h2, h3⟩
    · split at hq
      · cases hq
      · exact ⟨q, hq, h1, h2, h3⟩
    · split at hq
      · rename_i he; subst he
        obtain ⟨q', hq', rfl⟩ := Option.map_eq_some_iff.mp hq
        exact ⟨q', hq', h1, h2, h3⟩
      · exact ⟨q, hq, h1, h2, h3⟩

/-- A step changes no column of a menu link but its stage and its parent. -/
theorem link_columns (x : Uuid) : ∀ (steps : List PublishStep) (db : Db) (r : LinkRow),
    (apply src db steps).link x = some r →
    ∃ q, db.link x = some q ∧ q.path = r.path ∧ q.tenant = r.tenant
  | [], _, r, h => ⟨r, h, rfl, rfl⟩
  | st :: rest, db, r, h => by
    rw [apply, List.foldl_cons, ← apply] at h
    obtain ⟨q, hq, h1, h2⟩ := link_columns x rest _ r h
    cases st <;> simp only [applyStep, put] at hq <;> try exact ⟨q, hq, h1, h2⟩
    all_goals
      split at hq
      · first
        | (cases hq; done)
        | (rename_i he; subst he
           obtain ⟨q', hq', rfl⟩ := Option.map_eq_some_iff.mp hq
           exact ⟨q', hq', h1, h2⟩)
      · first
        | exact ⟨q, hq, h1, h2⟩
        | (obtain ⟨q', hq', rfl⟩ := Option.map_eq_some_iff.mp hq
           exact ⟨q', hq', h1, h2⟩)

theorem apply_append (db : Db) (a b : List PublishStep) :
    apply src db (a ++ b) = apply src (apply src db a) b := List.foldl_append

/-- A step that touches no menu link leaves them all as they are. -/
theorem links_untouched : ∀ (steps : List PublishStep) (db : Db),
    (∀ st ∈ steps, (∀ x, st ≠ .MoveMenuLink x) ∧ ∀ x, st ≠ .DeleteMenuLink x) →
    (apply src db steps).link = db.link
  | [], _, _ => rfl
  | st :: rest, db, h => by
    rw [apply, List.foldl_cons, ← apply,
      links_untouched rest _ fun x hx => h x (List.mem_cons_of_mem _ hx)]
    have := h st (List.mem_cons_self ..)
    cases st <;> first | rfl | exact absurd rfl (this.1 _) | exact absurd rfl (this.2 _)

/-- Moves leave every menu link under the parent it had. -/
theorem parents_unmoved (x : Uuid) : ∀ (steps : List PublishStep) (db : Db),
    (∀ st ∈ steps, ∀ x, st ≠ .DeleteMenuLink x) →
    ((apply src db steps).link x).map (·.parent) = (db.link x).map (·.parent)
  | [], _, _ => rfl
  | st :: rest, db, h => by
    rw [apply, List.foldl_cons, ← apply,
      parents_unmoved x rest _ fun x hx => h x (List.mem_cons_of_mem _ hx)]
    have := h st (List.mem_cons_self ..)
    cases st <;> first | rfl | exact absurd rfl (this _) | skip
    simp only [applyStep, put]
    split
    · rename_i he; subst he; cases db.link x <;> rfl
    · rfl

end Tables

/-! ## What a menu link hangs under once some are deleted -/

/-- `delete_in` on the menu link table: `d` goes, and its children hang under
its own parent. -/
def delLink (t : Uuid → Option LinkRow) (d : Uuid) : Uuid → Option LinkRow := fun i =>
  if i = d then none
  else (t i).map fun r => { r with parent := handedOn d ((t d).bind (·.parent)) r.parent }

theorem delLink_some {t : Uuid → Option LinkRow} {d i : Uuid} {r : LinkRow}
    (h : delLink t d i = some r) : i ≠ d ∧ ∃ q, t i = some q
      ∧ r = { q with parent := handedOn d ((t d).bind (·.parent)) q.parent } := by
  unfold delLink at h
  split at h
  · cases h
  · rename_i hn
    obtain ⟨q, hq, rfl⟩ := Option.map_eq_some_iff.mp h
    exact ⟨hn, q, hq, rfl⟩

/-- `Relation.TransGen` of steps that are themselves chains. -/
theorem chain_of_chains {α : Type} {R S : α → α → Prop}
    (h : ∀ a b, R a b → Relation.TransGen S a b) {a b : α} (hr : Relation.TransGen R a b) :
    Relation.TransGen S a b := by
  induction hr with
  | single h1 => exact h _ _ h1
  | tail _ h1 ih => exact Relation.TransGen.trans ih (h _ _ h1)

theorem up_of_delLink {t : Uuid → Option LinkRow} {d i p : Uuid} (h : Up (delLink t d) i p) :
    Relation.TransGen (Up t) i p := by
  obtain ⟨r, hr, hp⟩ := h
  obtain ⟨_, q, hq, rfl⟩ := delLink_some hr
  simp only [handedOn] at hp
  split at hp
  · rename_i he
    split at hp
    · cases hp
    · cases hd : t d with
      | none => rw [hd] at hp; cases hp
      | some u =>
        rw [hd] at hp
        exact .tail (.single ⟨q, hq, he⟩) ⟨u, hd, hp⟩
  · exact .single ⟨q, hq, hp⟩

/-- Deleting a link keeps the menu rules: its children pass to a parent they may
hang under, and nothing comes to be above itself. -/
theorem MenuRules.del {t : Uuid → Option LinkRow} (h : MenuRules t) (d : Uuid) :
    MenuRules (delLink t d) := by
  constructor
  · intro i row p hi hp
    obtain ⟨_, q, hq, rfl⟩ := delLink_some hi
    have surv : ∀ {u : Uuid} {w : LinkRow}, t u = some w → u ≠ d →
        ∃ w', delLink t d u = some w' ∧ w'.stage = w.stage := by
      intro u w hu hne
      exact ⟨{ w with parent := handedOn d ((t d).bind (·.parent)) w.parent },
        by unfold delLink; rw [ite_eq_right hne, hu]; rfl, rfl⟩
    simp only [handedOn] at hp
    split at hp
    · rename_i he
      split at hp
      · cases hp
      · rename_i hne
        cases hd : t d with
        | none => rw [hd] at hp; cases hp
        | some u =>
          rw [hd] at hp hne
          simp only [Option.bind_some] at hp hne
          obtain ⟨w, hw, hs⟩ := h.parent i q d hq he
          rw [hd] at hw; cases hw
          obtain ⟨v, hv, hs'⟩ := h.parent d u p hd hp
          obtain ⟨v', hv', hsv⟩ := surv hv (fun e => hne (e ▸ hp))
          refine ⟨v', hv', ?_⟩
          rw [hsv]
          rcases hs' with hs' | hs'
          · exact .inl hs'
          · rw [hs']; exact hs
    · rename_i hne
      obtain ⟨w, hw, hs⟩ := h.parent i q p hq hp
      obtain ⟨w', hw', hsw⟩ := surv hw (fun e => hne (e ▸ hp))
      exact ⟨w', hw', by rw [hsw]; exact hs⟩
  · exact fun i hl => h.noLoop i (chain_of_chains (fun _ _ => up_of_delLink) hl)

/-- Climbing from `x` past the links in `D` ends at `c`. -/
inductive Climbs (t : Uuid → Option LinkRow) (D : List Uuid) : Option Uuid → Option Uuid → Prop
  | top : Climbs t D none none
  | stop (p : Uuid) : p ∉ D → Climbs t D (some p) (some p)
  | step (p : Uuid) (row : LinkRow) (c : Option Uuid) : p ∈ D → t p = some row →
      Climbs t D row.parent c → Climbs t D (some p) c

theorem Climbs.unique {t : Uuid → Option LinkRow} {D : List Uuid} {x a b : Option Uuid}
    (ha : Climbs t D x a) (hb : Climbs t D x b) : a = b := by
  induction ha with
  | top => cases hb; rfl
  | stop p hp => cases hb with
    | stop => rfl
    | step _ _ _ hd => exact absurd hd hp
  | step p row c hd hr _ ih => cases hb with
    | stop _ hp => exact absurd hd hp
    | step _ row' _ _ hr' h' => rw [hr] at hr'; cases hr'; exact ih h'

theorem Climbs.not_mem {t : Uuid → Option LinkRow} {D : List Uuid} {x c : Option Uuid}
    (h : Climbs t D x c) : ∀ p, c = some p → p ∉ D := by
  induction h with
  | top => intro _ e; cases e
  | stop p hp => intro _ e; cases e; exact hp
  | step _ _ _ _ _ _ ih => exact ih

theorem climbs_before_delete {t : Uuid → Option LinkRow} {d : Uuid} {D : List Uuid}
    (rules : MenuRules t) {x c : Option Uuid}
    (h : Climbs (delLink t d) D x c) : x ≠ some d → Climbs t (d :: D) x c := by
  have hself : ∀ r, t d = some r → r.parent ≠ some d :=
    fun r hr hp => rules.noLoop d (.single ⟨r, hr, hp⟩)
  have hup : (t d).bind (·.parent) ≠ some d := by
    cases hd : t d with
    | none => simp
    | some r => simpa using hself r hd
  induction h with
  | top => exact fun _ => .top
  | stop p hp => exact fun hne => .stop p (by simp only [List.mem_cons, not_or]; exact ⟨fun e => hne (by rw [e]), hp⟩)
  | step p row c hp hr _ ih =>
    intro hne
    obtain ⟨_, q, hq, rfl⟩ := delLink_some hr
    simp only at ih
    refine .step p q c (List.mem_cons_of_mem _ hp) hq ?_
    by_cases he : q.parent = some d
    · have hh : handedOn d ((t d).bind (·.parent)) q.parent = (t d).bind (·.parent) := by
        unfold handedOn; rw [ite_eq_left he, ite_eq_right hup]
      rw [hh] at ih
      cases hd : t d with
      | none =>
        obtain ⟨_, hw, _⟩ := rules.parent p q d hq he
        rw [hd] at hw; cases hw
      | some u =>
        rw [hd] at ih
        rw [he]
        refine .step d u c (List.mem_cons_self ..) hd (ih ?_)
        rw [hd] at hup; exact hup
    · have hh : handedOn d ((t d).bind (·.parent)) q.parent = q.parent := by
        unfold handedOn; rw [ite_eq_right he]
      rw [hh] at ih; exact ih he

/-- What is left of a link once all of `D` are deleted: it hangs where the climb
past them ends. -/
theorem parent_after_deletes : ∀ (D : List Uuid) {t : Uuid → Option LinkRow}, MenuRules t →
    ∀ {i : Uuid} {r : LinkRow}, D.foldl delLink t i = some r →
    ∃ q, t i = some q ∧ Climbs t D q.parent r.parent
  | [], t, _, i, r, h => by
    refine ⟨r, h, ?_⟩
    cases hp : r.parent with
    | none => exact .top
    | some p => exact .stop p (by simp)
  | d :: D, t, rules, i, r, h => by
    rw [List.foldl_cons] at h
    obtain ⟨q', hq', hc⟩ := parent_after_deletes D (rules.del d) h
    obtain ⟨_, q, hq, rfl⟩ := delLink_some hq'
    refine ⟨q, hq, ?_⟩
    simp only at hc
    have hself : ∀ r, t d = some r → r.parent ≠ some d :=
      fun r hr hp => rules.noLoop d (.single ⟨r, hr, hp⟩)
    by_cases he : q.parent = some d
    · obtain ⟨u, hd, _⟩ := rules.parent i q d hq he
      have hh : handedOn d ((t d).bind (·.parent)) q.parent = u.parent := by
        unfold handedOn; rw [ite_eq_left he, hd, Option.bind_some, ite_eq_right (hself u hd)]
      rw [hh] at hc
      rw [he]
      exact .step d u _ (List.mem_cons_self ..) hd (climbs_before_delete rules hc (hself u hd))
    · have hh : handedOn d ((t d).bind (·.parent)) q.parent = q.parent := by
        unfold handedOn; rw [ite_eq_right he]
      rw [hh] at hc; exact climbs_before_delete rules hc he

theorem rules_after_deletes : ∀ (D : List Uuid) {t : Uuid → Option LinkRow}, MenuRules t →
    MenuRules (D.foldl delLink t)
  | [], _, h => h
  | d :: D, _, h => rules_after_deletes D (h.del d)

theorem links_after_deletes (src : Uuid) : ∀ (D : List Uuid) (db : Db),
    (apply src db (D.map .DeleteMenuLink)).link = D.foldl delLink db.link
  | [], _ => rfl
  | d :: D, db => by
    rw [List.map_cons, apply, List.foldl_cons, ← apply, links_after_deletes src D]; rfl

/-! ## The plan's climb is the one the deletes make -/

/-- What the climb of the plan says of where a link will hang. -/
def AboveIs (t : Uuid → Option LinkRow) (D : List Uuid) (x : Option Uuid) : Above → Prop
  | .Top => Climbs t D x none
  | .Live => ∃ p row, Climbs t D x (some p) ∧ t p = some row ∧ row.stage = LIVE_STAGE_ID
  | .Staged p => Climbs t D x (some p)
  | .Elsewhere _ => True

theorem AboveIs.step {t : Uuid → Option LinkRow} {D : List Uuid} {p : Uuid} {row : LinkRow}
    (hp : p ∈ D) (hr : t p = some row) : ∀ {a : Above}, AboveIs t D row.parent a →
    AboveIs t D (some p) a
  | .Top, h => Climbs.step p row _ hp hr h
  | .Live, ⟨q, w, h, h'⟩ => ⟨q, w, Climbs.step p row _ hp hr h, h'⟩
  | .Staged _, h => Climbs.step p row _ hp hr h
  | .Elsewhere _, _ => trivial

/-- The climb is right, and one round per link is enough of them: each round
passes another link, as none is above itself. -/
theorem climb_is_right {db : Db} {s : PublishSnapshot} (hr : Reads db s) (rules : MenuRules db.link)
    (gone : List Uuid) : ∀ (n : Nat) (x : Option Uuid) (seen : List Uuid), seen.Nodup →
    (∀ y ∈ seen, y ∈ s.menu_links.map (·.id) ++ s.parents.map (·.id)) →
    (∀ y ∈ seen, ∀ p, x = some p → Relation.TransGen (Up db.link) y p) →
    s.menu_links.length + s.parents.length + 1 ≤ seen.length + n →
    AboveIs db.link gone x (climb s gone n x)
  | 0, x, seen, hnd, hsub, _, hlen => by
    have := length_le_of_nodup _ _ hnd hsub
    simp only [List.length_append, List.length_map] at this
    omega
  | n + 1, none, _, _, _, _, _ => .top
  | n + 1, some id, seen, hnd, hsub, habove, hlen => by
    have next : ∀ {row : LinkRow}, db.link id = some row →
        id ∈ s.menu_links.map (·.id) ++ s.parents.map (·.id) →
        AboveIs db.link gone row.parent (climb s gone n row.parent) := by
      intro row hrow hin
      refine climb_is_right hr rules gone n row.parent (id :: seen) ?_ ?_ ?_ ?_
      · exact List.nodup_cons.mpr
          ⟨fun hm => rules.noLoop id (habove id hm id rfl), hnd⟩
      · intro y hy
        rcases List.mem_cons.mp hy with rfl | hy
        · exact hin
        · exact hsub y hy
      · intro y hy p hp
        rcases List.mem_cons.mp hy with rfl | hy
        · exact .single ⟨row, hrow, hp⟩
        · exact .tail (habove y hy id rfl) ⟨row, hrow, hp⟩
      · simp only [List.length_cons]; omega
    unfold climb
    split
    · rename_i row hrow
      obtain ⟨hm, hid⟩ := staged_link_some hrow
      have hdb := hr.links row hm
      rw [hid] at hdb
      split
      · rename_i hg
        exact .step (List.contains_iff_mem.mp hg) hdb
          (next hdb (by simp only [List.mem_append, List.mem_map]; exact .inl ⟨row, hm, hid⟩))
      · rename_i hg; exact .stop id fun h => hg (List.contains_iff_mem.mpr h)
    · rename_i row _ hrow
      have hm := lastWhere_some hrow
      have hid : row.id = id := by simpa using hm.2
      obtain ⟨w, hw, hp, hlive⟩ := hr.parents row hm.1
      rw [hid] at hw
      split
      · rename_i hg
        rw [← hp]
        exact .step (List.contains_iff_mem.mp hg) hw
          (next hw (by simp only [List.mem_append, List.mem_map]; exact .inr ⟨row, hm.1, hid⟩))
      · rename_i hg
        split
        · rename_i hl
          exact ⟨id, w, .stop id fun h => hg (List.contains_iff_mem.mpr h), hw, hlive hl⟩
        · trivial
    · trivial

theorem above_is_right {db : Db} {s : PublishSnapshot} (hr : Reads db s) (rules : MenuRules db.link)
    (gone : List Uuid) (l : StagedMenuLink) : AboveIs db.link gone l.parent (above s gone l) :=
  climb_is_right hr rules gone _ _ [] List.nodup_nil (by simp) (by simp) (by simp)

/-! ## The phases, for a run that has reached a step -/

/-- Everything `st` refers to is there: a revision's item is on Live; an alias
is there, and the item it leads to is on Live; a menu link is there, the item
its path names is on Live, no alias it leads through still waits on the stage,
and it hangs at the top level or under a link on Live. The other steps refer to
nothing but the row they write. -/
def Satisfied (src : Uuid) (db : Db) : PublishStep → Prop
  | .PublishRevision item _ => ItemLive db item
  | .MoveAlias id => ∃ row, db.alias id = some row ∧ PathLive db row.source
  | .MoveMenuLink id => ∃ row, db.link id = some row ∧ PathLive db row.path
      ∧ (item_of_path row.path = none →
        ∀ a w, db.alias a = some w → w.alias = row.path → w.stage ≠ src)
      ∧ ∀ p, row.parent = some p → LinkLive db p
  | _ => True

section Plan
variable {db : Db} {s : PublishSnapshot} {r : ConflictResolution}

theorem item_steps_only {st : PublishStep} (h : st ∈ (itemsOf s r).steps) :
    (∃ x, st = .MoveItem x) ∨ (∃ x v, st = .PublishRevision x v) ∨ ∃ x, st = .DeleteItem x := by
  rcases mem_items_steps.mp h with ⟨x, _, rfl⟩ | ⟨p, _, _, rfl⟩ | ⟨x, _, rfl⟩
  · exact .inl ⟨x, rfl⟩
  · exact .inr (.inl ⟨_, _, rfl⟩)
  · exact .inr (.inr ⟨x, rfl⟩)

/-- An item the plan takes to be on Live afterwards is, once the items phase
has run. -/
theorem live_after_is_live (hr : Reads db s) {x : Uuid}
    (h : live_after s (itemsOf s r) x = true) {rest : List PublishStep}
    (hrest : .DeleteItem x ∉ rest) :
    ItemLive (apply s.stage_id db ((itemsOf s r).steps ++ rest)) x := by
  unfold live_after at h
  simp only [Bool.and_eq_true, Bool.or_eq_true, List.any_eq_true, beq_iff_eq, List.contains_iff_mem,
    Bool.not_eq_true', ← Bool.not_eq_true] at h
  obtain ⟨h, hd⟩ := h
  have hd' : .DeleteItem x ∉ (itemsOf s r).steps ++ rest := by
    rw [List.mem_append, not_or]
    refine ⟨fun hm => ?_, hrest⟩
    rcases mem_items_steps.mp hm with ⟨_, _, e⟩ | ⟨_, _, _, e⟩ | ⟨y, hy, e⟩ <;> cases e
    exact hd hy
  unfold ItemLive
  rw [item_stage]
  rcases h with ⟨i, hi, rfl⟩ | h
  · rw [hr.liveItems i hi]; exact eff_keep hd'
  · obtain ⟨i, hi, rfl⟩ := (mem_moved_items.mp h).1
    rw [hr.items i hi]
    exact eff_moved hd' (List.mem_append_left _ (mem_items_steps.mpr (.inl ⟨_, h, rfl⟩)))

theorem fate_none {k : List Key} {items : ItemsPlan} {path : String}
    (h : item_fate s k items path = none) : ∀ x, item_of_path path = some x →
    live_after s items x = true := by
  intro x hx
  unfold item_fate at h; rw [hx] at h; dsimp only at h
  split at h
  · cases h
  · split at h
    · assumption
    · cases h

theorem alias_fate_none {k : List Key} {items : ItemsPlan} {a : StagedAlias}
    (h : alias_fate s k items a = none) : item_fate s k items a.source = none := by
  unfold alias_fate at h
  split at h
  · cases h
  · exact h

theorem link_fate_none {k : List Key} {items : ItemsPlan} {gone : List Uuid} {l : StagedMenuLink}
    (h : menu_link_fate s k items gone l = none) :
    item_fate s k items l.path = none
      ∧ (item_of_path l.path = none → unmoved_alias s k items gone l.path = none) := by
  unfold menu_link_fate at h
  split at h
  · cases h
  · split at h
    · rename_i ht
      have hn : item_of_path l.path = none := by simpa [through_alias] using ht
      exact ⟨by unfold item_fate; rw [hn], fun _ => h⟩
    · rename_i ht
      exact ⟨h, fun hn => absurd (by simp [through_alias, hn]) ht⟩

/-- Every alias of a moving link's path that the plan leaves moves too. -/
theorem unmoved_none {k : List Key} {items : ItemsPlan} {gone : List Uuid} {path : String}
    (h : unmoved_alias s k items gone path = none) {a : StagedAlias} (ha : a ∈ s.aliases)
    (hg : a.id ∉ gone) (hp : a.alias = path) : alias_fate s k items a = none := by
  have hin : alias_fate s k items a ∈ ((left_aliases s gone).filter fun b => b.alias == path).map
      (alias_fate s k items) := by
    refine List.mem_map.mpr ⟨a, ?_, rfl⟩
    simp only [left_aliases, List.mem_filter, Bool.not_eq_true', ← Bool.not_eq_true,
      List.contains_iff_mem, beq_iff_eq]
    exact ⟨⟨ha, hg⟩, hp⟩
  unfold unmoved_alias at h
  simp only at h
  split at h
  · cases h
  · rename_i h1
    split at h
    · cases h
    · rename_i h2
      cases hf : alias_fate s k items a with
      | none => rfl
      | some f =>
        rw [hf] at hin
        cases f
        · exact absurd (List.contains_iff_mem.mpr hin) h2
        · exact absurd (List.contains_iff_mem.mpr hin) h1

/-- The deleted aliases, deleted links, and moved aliases and links of the plan. -/
abbrev AD (s : PublishSnapshot) (r : ConflictResolution) :=
  deleted_aliases s (unwritten s r) (deleted_items s (unwritten s r))
@[inherit_doc AD] abbrev LD (s : PublishSnapshot) (r : ConflictResolution) :=
  deleted_links s (unwritten s r) (deleted_items s (unwritten s r))
@[inherit_doc AD] abbrev AM (s : PublishSnapshot) (r : ConflictResolution) :=
  movedAliases s (unwritten s r) (itemsOf s r)
@[inherit_doc AD] abbrev LM (s : PublishSnapshot) (r : ConflictResolution) :=
  movedLinks s (unwritten s r) (itemsOf s r)

theorem dependents_eq (s : PublishSnapshot) (r : ConflictResolution) :
    (dependentsOf s r).steps = (AD s r).map .DeleteAlias ++ ((LD s r).map .DeleteMenuLink
      ++ ((AM s r).map .MoveAlias ++ ((LM s r).map .MoveMenuLink ++ discards s))) := by
  rw [dependentsOf, dependents_steps_eq]; rfl

theorem moving_link_satisfied (hr : Reads db s) (rules : MenuRules db.link) {id : Uuid}
    {pre post : List Uuid} (hsplit : LM s r = pre ++ id :: post) :
    Satisfied s.stage_id (apply s.stage_id db ((itemsOf s r).steps ++ ((AD s r).map .DeleteAlias
      ++ ((LD s r).map .DeleteMenuLink ++ ((AM s r).map .MoveAlias
        ++ pre.map .MoveMenuLink))))) (.MoveMenuLink id) := by
  have hin : id ∈ LM s r := by rw [hsplit]; simp
  obtain ⟨l, hl, rfl, hnd, hf⟩ := mem_movedLinks hin
  obtain ⟨hf1, hf2⟩ := link_fate_none hf
  have hdb := hr.links l hl
  -- the row survives, under the parent the climb finds
  generalize hsteps : (itemsOf s r).steps ++ ((AD s r).map .DeleteAlias
      ++ ((LD s r).map .DeleteMenuLink ++ ((AM s r).map .MoveAlias
        ++ pre.map PublishStep.MoveMenuLink))) = steps
  have hnodel : .DeleteMenuLink l.id ∉ steps := by
    rw [← hsteps]
    simp only [List.mem_append, List.mem_map, not_or]
    refine ⟨fun h => ?_, by simp, ?_, by simp, by simp⟩
    · rcases item_steps_only h with ⟨_, e⟩ | ⟨_, _, e⟩ | ⟨_, e⟩ <;> cases e
    · rintro ⟨y, hy, e⟩; cases e; exact hnd hy
  have hst : ∃ t, ((apply s.stage_id db steps).link l.id).map (·.stage) = some t := by
    rw [link_stage, hdb]
    by_cases hm : .MoveMenuLink l.id ∈ steps
    · exact ⟨_, eff_moved hnodel hm⟩
    · refine ⟨s.stage_id, ?_⟩
      have : ∀ (xs : List PublishStep), .DeleteMenuLink l.id ∉ xs → .MoveMenuLink l.id ∉ xs →
          xs.foldl (eff s.stage_id (.MoveMenuLink l.id) (.DeleteMenuLink l.id)) (some s.stage_id)
            = some s.stage_id := by
        intro xs
        induction xs with
        | nil => intros; rfl
        | cons y ys ih =>
          intro h1 h2
          simp only [List.mem_cons, not_or] at h1 h2
          have : eff s.stage_id (.MoveMenuLink l.id) (.DeleteMenuLink l.id) (some s.stage_id) y
              = some s.stage_id := by
            unfold eff
            rw [ite_eq_right (fun e => h1.1 e.symm), ite_eq_right (fun e => h2.1 e.symm)]
          rw [List.foldl_cons, this]; exact ih h1.2 h2.2
      exact this steps hnodel hm
  obtain ⟨_, hst⟩ := hst
  obtain ⟨row, hrow, _⟩ := Option.map_eq_some_iff.mp hst
  obtain ⟨q, hq, hpath, _⟩ := link_columns _ _ _ _ _ hrow
  rw [hdb] at hq; cases hq
  simp only at hpath
  refine ⟨row, hrow, ?_, ?_, ?_⟩
  · intro x hx
    rw [← hpath] at hx
    rw [← hsteps]
    refine live_after_is_live hr (fate_none hf1 x hx) ?_
    simp
  · intro hn a w ha hw hstage
    have h1 : ((apply s.stage_id db steps).alias a).map (·.stage) = some s.stage_id := by
      rw [ha]; simp [hstage]
    rw [alias_stage] at h1
    obtain ⟨hdel, h2⟩ := eff_after h1
    rcases h2 with ⟨h2, h3⟩ | ⟨_, _, h3⟩
    · obtain ⟨row', hrow', hs'⟩ := Option.map_eq_some_iff.mp h2
      obtain ⟨b, hb, rfl⟩ := hr.allAliases a row' hrow' hs'
      obtain ⟨q', hq', ha', _⟩ := alias_columns _ _ _ _ _ ha
      rw [hr.aliases b hb] at hq'; cases hq'
      simp only at ha'
      have hng : b.id ∉ AD s r := fun hm => hdel (by
        rw [← hsteps]; simp only [List.mem_append, List.mem_map]
        exact .inr (.inl ⟨_, hm, rfl⟩))
      have hfa := unmoved_none (hf2 (by rw [hpath]; exact hn)) hb hng (by rw [ha', hw, hpath])
      have hmv : .MoveAlias b.id ∈ steps := by
        rw [← hsteps]; simp only [List.mem_append, List.mem_map]
        exact .inr (.inr (.inr (.inl ⟨_, mem_movedAliases.mpr ⟨b, hb, rfl, hng, hfa⟩, rfl⟩)))
      rcases h3 hmv with h3 | h3
      · exact hr.notLive h3
      · exact h3 rfl
    · exact hr.notLive h3
  · intro p hp
    -- the parent after the deletes is where the climb ends
    have hlinks : (apply s.stage_id db ((itemsOf s r).steps ++ ((AD s r).map .DeleteAlias
        ++ (LD s r).map .DeleteMenuLink))).link = (LD s r).foldl delLink db.link := by
      rw [apply_append, apply_append, links_after_deletes, links_untouched, links_untouched]
      · intro st h
        rcases item_steps_only h with ⟨_, rfl⟩ | ⟨_, _, rfl⟩ | ⟨_, rfl⟩ <;> simp
      · intro st h
        obtain ⟨_, _, rfl⟩ := List.mem_map.mp h; simp
    have hsteps' : steps = ((itemsOf s r).steps ++ ((AD s r).map .DeleteAlias
        ++ (LD s r).map .DeleteMenuLink)) ++ ((AM s r).map .MoveAlias
          ++ pre.map PublishStep.MoveMenuLink) := by
      rw [← hsteps]; simp only [List.append_assoc]
    have hpar : ((apply s.stage_id db steps).link l.id).map (·.parent)
        = (((LD s r).foldl delLink db.link) l.id).map (·.parent) := by
      rw [hsteps', apply_append, parents_unmoved, hlinks]
      intro st h x e
      rw [e] at h
      simp at h
    rw [hrow, Option.map_some, hp] at hpar
    obtain ⟨w, hw, hwp⟩ := Option.map_eq_some_iff.mp hpar.symm
    obtain ⟨q', hq', hc⟩ := parent_after_deletes _ rules hw
    rw [hdb] at hq'; cases hq'
    rw [hwp] at hc
    simp only at hc
    have hpD : p ∉ LD s r := hc.not_mem p rfl
    have hpdel : .DeleteMenuLink p ∉ steps := by
      rw [← hsteps]
      simp only [List.mem_append, List.mem_map, not_or]
      refine ⟨fun h => ?_, by simp, ?_, by simp, by simp⟩
      · rcases item_steps_only h with ⟨_, e⟩ | ⟨_, _, e⟩ | ⟨_, e⟩ <;> cases e
      · rintro ⟨y, hy, e⟩; cases e; exact hpD hy
    have hcm := movedLinks_order hsplit
    have habove := above_is_right hr rules (LD s r) l
    unfold can_move at hcm
    rw [staged_link_of (fun a ha b hb e => by
      have h1 := hr.links a ha; have h2 := hr.links b hb
      rw [e, h2] at h1
      obtain ⟨_, _, _, _⟩ := a; obtain ⟨_, _, _, _⟩ := b
      simp only [Option.some.injEq, LinkRow.mk.injEq] at h1 e ⊢
      simp_all) hl] at hcm
    simp only at hcm
    unfold LinkLive
    rw [link_stage]
    have hg : (itemsOf s r).deleted = deleted_items s (unwritten s r) := rfl
    rw [hg] at hcm
    cases hab : above s (LD s r) l with
    | Top => rw [hab] at habove; exact absurd (habove.unique hc) (by simp)
    | Live =>
      rw [hab] at habove
      obtain ⟨p', w', h1, h2, h3⟩ := habove
      have := h1.unique hc; cases this
      rw [h2, Option.map_some, h3]; exact eff_keep hpdel
    | Staged p' =>
      rw [hab] at habove hcm
      have := habove.unique hc; cases this
      have hmem : p ∈ pre := List.contains_iff_mem.mp hcm
      obtain ⟨m, hm, rfl, _⟩ := mem_movedLinks (s := s) (id := p)
        (show p ∈ LM s r by rw [hsplit]; exact List.mem_append_left _ hmem)
      rw [hr.links m hm]
      refine eff_moved hpdel ?_
      rw [← hsteps]; simp only [List.mem_append, List.mem_map]
      exact .inr (.inr (.inr (.inr ⟨_, hmem, rfl⟩)))
    | Elsewhere _ => rw [hab] at hcm; cases hcm

theorem eff_survives {src : Uuid} {mv dl : PublishStep} : ∀ {steps : List PublishStep} {t : Uuid},
    dl ∉ steps → ∃ u, steps.foldl (eff src mv dl) (some t) = some u
  | [], t, _ => ⟨t, rfl⟩
  | st :: rest, t, h => by
    simp only [List.mem_cons, not_or] at h
    rw [List.foldl_cons]
    unfold eff
    rw [ite_eq_right (fun e => h.1 e.symm)]
    split
    · exact eff_survives h.2
    · exact eff_survives h.2

theorem not_deleted_item {x : Uuid} (h : x ∉ deleted_items s (unwritten s r))
    {steps : List PublishStep} (hs : ∀ st ∈ steps, st ∈ (plan_publish s r).steps) :
    .DeleteItem x ∉ steps := fun hm => h (deleteItem_mem (hs _ hm))

/-- Every step finds what it refers to already there: an item goes to Live before the aliases and menu links that lead to it, and a menu link before the ones under it. -/
theorem every_reference_is_written_first (hr : Reads db s) (rules : MenuRules db.link)
    (r : ConflictResolution) (pre : List PublishStep) (st : PublishStep) (post : List PublishStep)
    (h : (plan_publish s r).steps = pre ++ st :: post) :
    Satisfied s.stage_id (apply s.stage_id db pre) st := by
  have hmem : st ∈ (plan_publish s r).steps := by rw [h]; simp
  have hpre : ∀ x ∈ pre, x ∈ (plan_publish s r).steps := fun x hx => by rw [h]; simp [hx]
  have he : (plan_publish s r).steps = (itemsOf s r).steps ++ (dependentsOf s r).steps := by
    rcases steps_eq s r with ⟨_, _, he⟩ | he
    · rw [he] at hmem; cases hmem
    · exact he
  cases st with
  | PublishRevision item rev =>
    obtain ⟨p, hp, rfl, _⟩ := revision_mem hmem
    obtain ⟨_, _, ⟨i, hi, hid⟩, hnd⟩ := mem_published_revisions.mp hp
    show ItemLive _ _
    unfold ItemLive
    rw [item_stage, ← hid, hr.liveItems i hi]
    exact eff_keep (hid ▸ not_deleted_item hnd hpre)
  | MoveAlias id =>
    obtain ⟨a, ha, rfl, hng, hf⟩ := mem_movedAliases.mp (moveAlias_mem hmem)
    have hni : PublishStep.MoveAlias a.id ∉ (itemsOf s r).steps := fun hm => by
      rcases item_steps_only hm with ⟨_, e⟩ | ⟨_, _, e⟩ | ⟨_, e⟩ <;> cases e
    obtain ⟨pre', rfl, hrest⟩ := split_right (h.symm.trans he) hni
    have hnd : .DeleteAlias a.id ∉ (itemsOf s r).steps ++ pre' := fun hm =>
      hng (deleteAlias_mem (hpre _ hm))
    obtain ⟨u, hu⟩ := eff_survives (src := s.stage_id) (mv := .MoveAlias a.id) (t := s.stage_id) hnd
    have hst : ((apply s.stage_id db ((itemsOf s r).steps ++ pre')).alias a.id).map (·.stage)
        = some u := by rw [alias_stage, hr.aliases a ha]; exact hu
    obtain ⟨row, hrow, _⟩ := Option.map_eq_some_iff.mp hst
    obtain ⟨q, hq, _, hsrc, _⟩ := alias_columns _ _ _ _ _ hrow
    rw [hr.aliases a ha] at hq; cases hq
    refine ⟨row, hrow, fun x hx => ?_⟩
    rw [← hsrc] at hx
    refine live_after_is_live hr (fate_none (alias_fate_none hf) x hx) ?_
    intro hm
    have : PublishStep.DeleteItem x ∈ (dependentsOf s r).steps := by rw [hrest]; simp [hm]
    rw [dependents_eq] at this
    simp [mem_discards] at this
  | MoveMenuLink id =>
    have hni : PublishStep.MoveMenuLink id ∉ (itemsOf s r).steps := fun hm => by
      rcases item_steps_only hm with ⟨_, e⟩ | ⟨_, _, e⟩ | ⟨_, e⟩ <;> cases e
    obtain ⟨p1, rfl, h1⟩ := split_right (h.symm.trans he) hni
    rw [dependents_eq] at h1
    obtain ⟨p2, rfl, h2⟩ := split_right h1.symm (by simp)
    obtain ⟨p3, rfl, h3⟩ := split_right h2.symm (by simp)
    obtain ⟨p4, rfl, h4⟩ := split_right h3.symm (by simp)
    obtain ⟨post', h5⟩ := split_left h4.symm (by simp [mem_discards])
    obtain ⟨pre5, rest5, hLM, hpre5, hrest5⟩ := List.map_eq_append_iff.mp h5
    obtain ⟨id', post5, rfl, hid, _⟩ := List.map_eq_cons_iff.mp hrest5
    cases hid
    rw [← hpre5]
    exact moving_link_satisfied hr rules hLM
  | _ => trivial

/-! ## Nothing dangles afterwards -/

theorem rules_after_move {src : Uuid} {t : Uuid → Option LinkRow} (h : MenuRules t) {id : Uuid}
    (hp : ∀ row p, t id = some row → row.parent = some p →
      (t p).map (·.stage) = some LIVE_STAGE_ID) :
    MenuRules (put t id ((t id).map fun r => { r with stage := liveIf src r.stage })) := by
  have back : ∀ {i row}, put t id ((t id).map fun r => { r with stage := liveIf src r.stage }) i
      = some row → ∃ q, t i = some q ∧ row.parent = q.parent
        ∧ row.stage = if i = id then liveIf src q.stage else q.stage := by
    intro i row hi
    unfold put at hi
    split at hi
    · rename_i e; subst e
      obtain ⟨q, hq, rfl⟩ := Option.map_eq_some_iff.mp hi
      exact ⟨q, hq, rfl, by simp⟩
    · rename_i e; exact ⟨row, hi, rfl, by simp [e]⟩
  have forth : ∀ {i q}, t i = some q → ∃ row,
      put t id ((t id).map fun r => { r with stage := liveIf src r.stage }) i = some row
        ∧ row.stage = if i = id then liveIf src q.stage else q.stage := by
    intro i q hi
    unfold put
    by_cases e : i = id
    · subst e; exact ⟨{ q with stage := liveIf src q.stage }, by simp [hi], by simp⟩
    · exact ⟨q, by simp [e, hi], by simp [e]⟩
  constructor
  · intro i row p hi hpar
    obtain ⟨q, hq, h1, h2⟩ := back hi
    rw [h1] at hpar
    obtain ⟨w, hw, hs⟩ := h.parent i q p hq hpar
    obtain ⟨w', hw', hs'⟩ := forth hw
    refine ⟨w', hw', ?_⟩
    by_cases e : i = id
    · subst e
      have := hp q p hq hpar
      rw [hw] at this
      have hwl : w.stage = LIVE_STAGE_ID := by simpa using this
      left; rw [hs', hwl]; split
      · exact liveIf_live src
      · rfl
    · rw [h2, ite_eq_right e, hs']
      rcases hs with hs | hs
      · left; rw [hs]; split
        · exact liveIf_live src
        · rfl
      · rw [hs]; split
        · unfold liveIf; split
          · exact .inl rfl
          · exact .inr rfl
        · exact .inr rfl
  · intro i hl
    refine h.noLoop i (chain_of_chains (fun a b hab => ?_) hl)
    obtain ⟨row, hrow, hpar⟩ := hab
    obtain ⟨q, hq, h1, _⟩ := back hrow
    exact .single ⟨q, hq, h1 ▸ hpar⟩

theorem rules_kept (src : Uuid) : ∀ (steps : List PublishStep) (db : Db), MenuRules db.link →
    (∀ pre st post, steps = pre ++ st :: post → Satisfied src (apply src db pre) st) →
    MenuRules (apply src db steps).link
  | [], _, h, _ => h
  | st :: rest, db, h, hs => by
    rw [apply, List.foldl_cons, ← apply]
    refine rules_kept src rest _ ?_ fun pre x post e => ?_
    · have := hs [] st rest rfl
      cases st with
      | DeleteMenuLink id => exact h.del id
      | MoveMenuLink id =>
        obtain ⟨row, hrow, _, _, hp⟩ := this
        exact rules_after_move h fun row' p h1 h2 => by
          have h3 : db.link id = some row := hrow
          rw [h3] at h1; cases h1; exact hp p h2
      | _ => exact h
    · have := hs (st :: pre) x post (by rw [e]; rfl)
      rwa [apply, List.foldl_cons, ← apply] at this

theorem deleted_of_step {x : Uuid} (hx : .DeleteItem x ∈ (plan_publish s r).steps) :
    x ∈ item_deletions s := (mem_deleted_items.mp (deleteItem_mem hx)).1

theorem dep_step {st : PublishStep} (hw : (plan_publish s r).steps ≠ [])
    (h : st ∈ (dependentsOf s r).steps) : st ∈ (plan_publish s r).steps := by
  rcases steps_eq s r with ⟨_, _, he⟩ | he
  · exact absurd he hw
  · rw [he]; exact List.mem_append_right _ h

/-- An item on Live that the plan does not delete is on Live afterwards. -/
theorem item_stays {x : Uuid} (hx : ItemLive db x) (hd : .DeleteItem x ∉ (plan_publish s r).steps) :
    ItemLive (apply s.stage_id db (plan_publish s r).steps) x := by
  unfold ItemLive at hx ⊢; rw [item_stage, hx]; exact eff_keep hd

/-- What a moved alias or menu link leads to is on Live at the end. -/
theorem moved_target_live (hr : Reads db s) {path : String} {x : Uuid}
    (hw : (plan_publish s r).steps ≠ [])
    (hf : item_fate s (unwritten s r) (itemsOf s r) path = none) (hx : item_of_path path = some x) :
    ItemLive (apply s.stage_id db (plan_publish s r).steps) x := by
  rcases steps_eq s r with ⟨_, _, he⟩ | he
  · exact absurd he hw
  · rw [he]
    refine live_after_is_live hr (fate_none hf x hx) ?_
    rw [dependents_eq]; simp [mem_discards]

/-- A publish leaves no new dangling reference on Live: every Live alias and menu link leads to an item on Live unless it already led nowhere before, and every menu link hangs under one on Live or its own stage, never above itself. -/
theorem a_publish_leaves_nothing_dangling (hr : Reads db s) (rules : MenuRules db.link)
    (r : ConflictResolution) :
    let after := apply s.stage_id db (plan_publish s r).steps
    (∀ a row x, after.alias a = some row → row.stage = LIVE_STAGE_ID →
        item_of_path row.source = some x →
        ItemLive after x ∨ (AliasLive db a ∧ ¬ ItemLive db x))
    ∧ (∀ l row x, after.link l = some row → row.stage = LIVE_STAGE_ID →
        item_of_path row.path = some x →
        ItemLive after x ∨ (LinkLive db l ∧ ¬ ItemLive db x))
    ∧ MenuRules after.link := by
  intro after
  refine ⟨?_, ?_, rules_kept _ _ _ rules (every_reference_is_written_first hr rules r)⟩
  · intro a row x ha hs hx
    have h1 : (after.alias a).map (·.stage) = some LIVE_STAGE_ID := by rw [ha]; simp [hs]
    obtain ⟨q, hq, _, hsrc, _⟩ := alias_columns _ _ _ _ _ ha
    rw [← hsrc] at hx
    rw [show after = apply _ _ _ from rfl, alias_stage] at h1
    obtain ⟨hnd, ⟨h1, _⟩ | ⟨h1, hm, _⟩⟩ := eff_after h1
    · by_cases hxl : ItemLive db x
      · refine .inl (item_stays hxl fun hd => hnd ?_)
        have hqs : q.stage = LIVE_STAGE_ID := by rw [hq] at h1; simpa using h1
        have hw : (plan_publish s r).steps ≠ [] := fun e => by rw [e] at hd; cases hd
        obtain ⟨b, hb, rfl⟩ := hr.allLiveAliases a q x hq hqs hx (deleted_of_step hd)
        rw [hr.liveAliases b hb] at hq; cases hq
        refine dep_step hw ?_
        rw [dependents_eq]
        refine List.mem_append_left _ (List.mem_map.mpr ⟨b.id, ?_, rfl⟩)
        refine mem_deleted_aliases.mpr ⟨.inl ⟨⟨b.id, b.tenant, b.alias⟩, mem_cascade_aliases.mpr
          (.inl ⟨b, hb, mem_pointsInto.mpr ⟨x, hx, deleteItem_mem hd⟩, rfl⟩), rfl⟩, ?_⟩
        intro c hc hp he
        obtain ⟨y, hy, hk⟩ := mem_pointsInto.mp hp
        have h2 := hr.liveAliases c hc
        rw [he, hr.liveAliases b hb] at h2
        have h3 : b.source = c.source := by simpa using congrArg (Option.map (·.source)) h2
        rw [← h3] at hy
        have hx' : item_of_path b.source = some x := hx
        rw [hx'] at hy; cases hy
        exact (mem_kept_items.mp hk).2 (deleteItem_mem hd)
      · exact .inr ⟨h1, hxl⟩
    · have hw : (plan_publish s r).steps ≠ [] := fun e => by rw [e] at hm; cases hm
      obtain ⟨b, hb, rfl, _, hf⟩ := mem_movedAliases.mp (moveAlias_mem hm)
      rw [hr.aliases b hb] at hq; cases hq
      exact .inl (moved_target_live hr hw (alias_fate_none hf) hx)
  · intro l row x hl hs hx
    have h1 : (after.link l).map (·.stage) = some LIVE_STAGE_ID := by rw [hl]; simp [hs]
    obtain ⟨q, hq, hpath, _⟩ := link_columns _ _ _ _ _ hl
    rw [← hpath] at hx
    rw [show after = apply _ _ _ from rfl, link_stage] at h1
    obtain ⟨hnd, ⟨h1, _⟩ | ⟨h1, hm, _⟩⟩ := eff_after h1
    · by_cases hxl : ItemLive db x
      · refine .inl (item_stays hxl fun hd => hnd ?_)
        have hqs : q.stage = LIVE_STAGE_ID := by rw [hq] at h1; simpa using h1
        have hw : (plan_publish s r).steps ≠ [] := fun e => by rw [e] at hd; cases hd
        obtain ⟨m, hm, rfl⟩ := hr.allLiveLinks l q hq hqs (.inl ⟨x, hx, deleted_of_step hd⟩)
        obtain ⟨w, hw', _, hp, _⟩ := hr.liveLinks m hm
        rw [hq] at hw'; cases hw'
        have hxm : item_of_path m.path = some x := by rw [← hp]; exact hx
        refine dep_step hw ?_
        rw [dependents_eq]
        refine List.mem_append_right _ (List.mem_append_left _
          (List.mem_map.mpr ⟨m.id, ?_, rfl⟩))
        refine mem_deleted_links.mpr ⟨.inl ⟨mem_cascade_links.mpr (.inl ⟨m, hm,
          link_taken_iff.mpr (.inl ⟨x, hxm, deleteItem_mem hd⟩), rfl⟩), ?_⟩, ?_⟩
        · -- not one that leads through an alias: its path names an item
          intro hc
          obtain ⟨p, t, hin, ht⟩ : ∃ p t, ((∃ n ∈ s.live.menu_links, n.id = m.id ∧ n.path = p
              ∧ n.tenant = t) ∨ ∃ n ∈ s.menu_links, n.id = m.id ∧ n.path = p ∧ n.tenant = t)
              ∧ item_of_path p = none := by
            simp only [links_of_aliases_that_stay, List.mem_append, List.mem_map, List.mem_filter,
              through_kept_live_alias, through_alias, Bool.or_eq_true, Bool.and_eq_true,
              Option.isNone_iff_eq_none] at hc
            rcases hc with ⟨n, ⟨hn, hp, _⟩, he⟩ | ⟨n, ⟨hn, ⟨hp, _⟩ | ⟨hp, _⟩⟩, he⟩
            · exact ⟨_, _, .inl ⟨n, hn, he, rfl, rfl⟩, hp⟩
            · exact ⟨_, _, .inr ⟨n, hn, he, rfl, rfl⟩, hp⟩
            · exact ⟨_, _, .inr ⟨n, hn, he, rfl, rfl⟩, hp⟩
          rcases hin with ⟨n, hn, he, rfl, _⟩ | ⟨n, hn, he, _⟩
          · obtain ⟨w, hw', _, hp', _⟩ := hr.liveLinks n hn
            rw [he, hq] at hw'; cases hw'
            rw [← hp', hx] at ht; cases ht
          · have := hr.links n hn
            rw [he, hq] at this; cases this
            exact hr.notLive hqs
        · intro hk
          obtain ⟨n, hn, he, hk⟩ := mem_kept_links.mp hk
          obtain ⟨w, hw', _, hp', _⟩ := hr.liveLinks n hn
          rw [he, hq] at hw'; cases hw'
          rw [← hp'] at hk
          rcases hk with ⟨y, hy, hk⟩ | ⟨hy, _⟩
          · rw [hx] at hy; cases hy
            exact (mem_kept_items.mp hk).2 (deleteItem_mem hd)
          · rw [hx] at hy; cases hy
      · exact .inr ⟨h1, hxl⟩
    · have hw : (plan_publish s r).steps ≠ [] := fun e => by rw [e] at hm; cases hm
      obtain ⟨m, hm', rfl, _, hf⟩ := mem_movedLinks (moveMenuLink_mem hm)
      rw [hr.links m hm'] at hq; cases hq
      exact .inl (moved_target_live hr hw (link_fate_none hf).1 hx)

/-- Every Live alias and menu link leads to an item on Live, when its path names
one (`/item/{id}`), and the menu keeps its rules. A menu link through an alias
names no item, so nothing is said of it here: `no_menu_link_outlives_its_alias`
covers it when a page is deleted. A stage that deletes only the alias leaves the
link, as deleting an alias by hand does. -/
structure ReferenceClosed (db : Db) : Prop where
  aliases : ∀ a row, db.alias a = some row → row.stage = LIVE_STAGE_ID → PathLive db row.source
  links : ∀ l row, db.link l = some row → row.stage = LIVE_STAGE_ID → PathLive db row.path
  menu : MenuRules db.link

/-- A publish of any stage, with any resolution, takes a site whose Live references all lead somewhere to one whose Live references all lead somewhere. -/
theorem a_publish_keeps_references_closed (hr : Reads db s) (closed : ReferenceClosed db)
    (r : ConflictResolution) :
    ReferenceClosed (apply s.stage_id db (plan_publish s r).steps) := by
  obtain ⟨h1, h2, h3⟩ := a_publish_leaves_nothing_dangling hr closed.menu r
  refine ⟨fun a row ha hs x hx => ?_, fun l row hl hs x hx => ?_, h3⟩
  · rcases h1 a row x ha hs hx with h | ⟨hb, hn⟩
    · exact h
    · obtain ⟨q, hq, _, hsrc, _⟩ := alias_columns _ _ _ _ _ ha
      rw [AliasLive, hq] at hb
      exact absurd (closed.aliases a q hq (by simpa using hb) x (hsrc ▸ hx)) hn
  · rcases h2 l row x hl hs hx with h | ⟨hb, hn⟩
    · exact h
    · obtain ⟨q, hq, hp, _⟩ := link_columns _ _ _ _ _ hl
      rw [LinkLive, hq] at hb
      exact absurd (closed.links l q hq (by simpa using hb) x (hp ▸ hx)) hn

theorem alias_stays {a : Uuid} (ha : AliasLive db a)
    (hd : .DeleteAlias a ∉ (plan_publish s r).steps) :
    AliasLive (apply s.stage_id db (plan_publish s r).steps) a := by
  unfold AliasLive at ha ⊢; rw [alias_stage, ha]; exact eff_keep hd

/-- When a publish deletes a page, no menu link on Live is left leading through that page's old address: the link goes too, unless another Live alias of the same address still serves it. -/
theorem no_menu_link_outlives_its_alias (hr : Reads db s) (hs : Storable s)
    (r : ConflictResolution) (a : Uuid) (old : AliasRow) (x : Uuid) (ha : db.alias a = some old)
    (hlive : old.stage = LIVE_STAGE_ID) (hx : item_of_path old.source = some x)
    (hd : .DeleteItem x ∈ (plan_publish s r).steps) (l : Uuid) (row : LinkRow)
    (hl : (apply s.stage_id db (plan_publish s r).steps).link l = some row)
    (hls : row.stage = LIVE_STAGE_ID) (hpath : row.path = old.alias)
    (hsite : same_site old.tenant row.tenant = true) (hn : item_of_path row.path = none) :
    ∃ b new, (apply s.stage_id db (plan_publish s r).steps).alias b = some new
      ∧ new.stage = LIVE_STAGE_ID ∧ new.alias = row.path
      ∧ same_site new.tenant row.tenant = true := by
  have hw : (plan_publish s r).steps ≠ [] := fun e => by rw [e] at hd; cases hd
  obtain ⟨b, hb, rfl⟩ := hr.allLiveAliases a old x ha hlive hx (deleted_of_step hd)
  rw [hr.liveAliases b hb] at ha; cases ha
  simp only at hx hpath hsite
  have hcasc : (⟨b.id, b.tenant, b.alias⟩ : AliasRef) ∈ cascade_aliases s (unwritten s r)
      (deleted_items s (unwritten s r)) := mem_cascade_aliases.mpr
    (.inl ⟨b, hb, mem_pointsInto.mpr ⟨x, hx, deleteItem_mem hd⟩, rfl⟩)
  -- a Live alias of the path that the plan does not delete serves the link
  have serve : ∀ c, .DeleteAlias c ∉ (plan_publish s r).steps → ∀ w, db.alias c = some w →
      w.stage = LIVE_STAGE_ID → w.alias = row.path → same_site w.tenant row.tenant = true →
      ∃ b new, (apply s.stage_id db (plan_publish s r).steps).alias b = some new
        ∧ new.stage = LIVE_STAGE_ID ∧ new.alias = row.path
        ∧ same_site new.tenant row.tenant = true := by
    intro c hc w hw hws hwa hwt
    have h1 : AliasLive (apply s.stage_id db (plan_publish s r).steps) c :=
      alias_stays (by unfold AliasLive; rw [hw]; simp [hws]) hc
    obtain ⟨new, hnew, hns⟩ := Option.map_eq_some_iff.mp h1
    obtain ⟨q, hq, h2, _, h3⟩ := alias_columns _ _ _ _ _ hnew
    rw [hw] at hq; cases hq
    exact ⟨c, new, hnew, hns, h2 ▸ hwa, h3 ▸ hwt⟩
  have byRow : through_kept_live_alias s (unwritten s r) row.path row.tenant = true →
      ∃ b new, (apply s.stage_id db (plan_publish s r).steps).alias b = some new
        ∧ new.stage = LIVE_STAGE_ID ∧ new.alias = row.path
        ∧ same_site new.tenant row.tenant = true := by
    intro h
    simp only [through_kept_live_alias, Bool.and_eq_true, List.any_eq_true, beq_iff_eq,
      List.contains_iff_mem] at h
    obtain ⟨_, k, hk, ⟨⟨hkind, hskip⟩, hlab⟩, ht⟩ := h
    obtain ⟨w, hw, hws, hwa, hwt⟩ := hr.liveRows k hk hkind
    refine serve k.id (fun hdel => ?_) w hw hws (hwa.trans hlab) (hwt ▸ ht)
    rcases (mem_deleted_aliases.mp (deleteAlias_mem hdel)).1 with ⟨c, hc, he⟩ | ⟨_, hnk⟩
    · rcases mem_cascade_aliases.mp hc with ⟨c', hc', _, rfl⟩ | ⟨c', hc', _, _, rfl⟩
      · simp only at he
        refine skipped_live_alias_not_deleted hs hc' (by rw [he]; exact hskip) ?_
        rw [he]; exact deleteAlias_mem hdel
      · simp only at he
        have := hr.aliases c' hc'
        rw [he, hw] at this; cases this
        exact hr.notLive hws
    · exact hnk hskip
  have byKept : l ∈ kept_links s (kept_items s (deleted_items s (unwritten s r))) →
      ∃ b new, (apply s.stage_id db (plan_publish s r).steps).alias b = some new
        ∧ new.stage = LIVE_STAGE_ID ∧ new.alias = row.path
        ∧ same_site new.tenant row.tenant = true := by
    intro h
    obtain ⟨n, hn', rfl, hk0⟩ := mem_kept_links.mp h
    obtain ⟨q, hq, hqp, hqt⟩ := link_columns _ _ _ _ _ hl
    obtain ⟨w, hw', _, hwp, hwt⟩ := hr.liveLinks n hn'
    rw [hq] at hw'; cases hw'
    have hp : n.path = row.path := hwp.symm.trans hqp
    have ht : n.tenant = row.tenant := hwt.symm.trans hqt
    rw [hp, ht, hn] at hk0
    rcases hk0 with ⟨_, h, _⟩ | ⟨_, c, hc, hk, hca, hct⟩
    · cases h
    · exact serve c.id (fun hdel => (mem_deleted_aliases.mp (deleteAlias_mem hdel)).2 c hc hk rfl)
        _ (hr.liveAliases c hc) rfl hca hct
  have taken : link_taken (cascade_aliases s (unwritten s r) (deleted_items s (unwritten s r)))
      (deleted_items s (unwritten s r)) row.path row.tenant = true :=
    link_taken_iff.mpr (.inr ⟨hn, _, hcasc, hpath.symm, hsite⟩)
  have notDeleted : ∀ {k : Uuid}, .DeleteMenuLink k ∉ (plan_publish s r).steps → k ∉ LD s r :=
    fun h hm => h (dep_step hw (by
      rw [dependents_eq]
      exact List.mem_append_right _ (List.mem_append_left _ (List.mem_map.mpr ⟨_, hm, rfl⟩))))
  have h1 : ((apply s.stage_id db (plan_publish s r).steps).link l).map (·.stage)
      = some LIVE_STAGE_ID := by rw [hl]; simp [hls]
  obtain ⟨q, hq, hqp, hqt⟩ := link_columns _ _ _ _ _ hl
  rw [link_stage] at h1
  obtain ⟨hnd, ⟨h1, _⟩ | ⟨h1, hm, _⟩⟩ := eff_after h1
  · -- it was on Live already
    have hqs : q.stage = LIVE_STAGE_ID := by rw [hq] at h1; simpa using h1
    obtain ⟨m, hm, rfl⟩ := hr.allLiveLinks l q hq hqs (.inr ⟨b, hb, by rw [hqp, hpath]⟩)
    obtain ⟨w, hw', _, hwp, hwt⟩ := hr.liveLinks m hm
    rw [hq] at hw'; cases hw'
    have hp : m.path = row.path := hwp.symm.trans hqp
    have ht : m.tenant = row.tenant := hwt.symm.trans hqt
    have hc : m.id ∈ cascade_links s (unwritten s r) (deleted_items s (unwritten s r)) :=
      mem_cascade_links.mpr (.inl ⟨m, hm, by rw [hp, ht]; exact taken, rfl⟩)
    by_cases hk : m.id ∈ kept_links s (kept_items s (deleted_items s (unwritten s r)))
    · exact byKept hk
    · by_cases ha : m.id ∈ links_of_aliases_that_stay s (unwritten s r)
      · simp only [links_of_aliases_that_stay, List.mem_append, List.mem_map, List.mem_filter] at ha
        rcases ha with ⟨n, ⟨hn', h⟩, he⟩ | ⟨n, ⟨hn', _⟩, he⟩
        · obtain ⟨w, hw', _, hwp', hwt'⟩ := hr.liveLinks n hn'
          rw [he, hq] at hw'; cases hw'
          rw [← hwp', ← hwt', hqp, hqt] at h
          exact byRow h
        · have := hr.links n hn'
          rw [he, hq] at this; cases this
          exact absurd hqs hr.notLive
      · exact absurd (mem_deleted_links.mpr ⟨.inl ⟨hc, ha⟩, hk⟩) (notDeleted hnd)
  · -- it moved there with this publish
    obtain ⟨m, hm', rfl, hng, hf⟩ := mem_movedLinks (moveMenuLink_mem hm)
    have hdb := hr.links m hm'
    rw [hdb] at hq; cases hq
    simp only at hqp hqt
    have hskip : rowKey MENU_LINK m.id ∉ unwritten s r := fun h => by
      unfold menu_link_fate at hf
      rw [ite_eq_left (show menu_link_skipped _ _ = true from List.contains_iff_mem.mpr h)] at hf
      cases hf
    have hc : m.id ∈ cascade_links s (unwritten s r) (deleted_items s (unwritten s r)) :=
      mem_cascade_links.mpr (.inr ⟨m, hm', hskip, by rw [hqp, hqt]; exact taken, rfl⟩)
    by_cases hk : m.id ∈ kept_links s (kept_items s (deleted_items s (unwritten s r)))
    · exact byKept hk
    · by_cases ha : m.id ∈ links_of_aliases_that_stay s (unwritten s r)
      · simp only [links_of_aliases_that_stay, List.mem_append, List.mem_map, List.mem_filter,
          Bool.or_eq_true, Bool.and_eq_true, List.any_eq_true, beq_iff_eq] at ha
        rcases ha with ⟨n, ⟨hn', _⟩, he⟩ | ⟨n, ⟨hn', h⟩, he⟩
        · obtain ⟨w, hw', hws, _⟩ := hr.liveLinks n hn'
          rw [he, hdb] at hw'; cases hw'
          exact absurd hws hr.notLive
        · obtain rfl := hs.linkIds n hn' m hm' he
          rw [hqp, hqt] at h
          rcases h with h | ⟨_, c, hc', ⟨hstay, hca⟩, _⟩
          · exact byRow h
          · have hc2 : (URL_ALIAS, c.alias) ∈ unwritten s r ∨ ∃ y, item_of_path c.source = some y
                ∧ rowKey ITEM y ∈ unwritten s r := by
              unfold staged_alias_stays at hstay
              rw [Bool.or_eq_true] at hstay
              rcases hstay with h | h
              · exact .inl (List.contains_iff_mem.mp h)
              · split at h
                · rename_i y hy; exact .inr ⟨y, hy, mem_item_skipped.mp h⟩
                · cases h
            have := unmoved_of_left (items := itemsOf s r) hc'
              (staged_alias_not_deleted hs hc' hc2) (alias_fate_of_skipped hc2)
            rw [hca, ← hqp] at this
            exact absurd ((link_fate_none hf).2 (by rw [hqp]; exact hn)) this
      · exact absurd (mem_deleted_links.mpr ⟨.inl ⟨hc, ha⟩, hk⟩) hng

/-- Steps that move and delete neither the alias nor the menu link of a stage
column leave it. -/
theorem eff_untouched {src : Uuid} {mv dl : PublishStep} : ∀ {steps : List PublishStep}
    {o : Option Uuid}, mv ∉ steps → dl ∉ steps → steps.foldl (eff src mv dl) o = o
  | [], _, _, _ => rfl
  | st :: rest, o, hm, hd => by
    simp only [List.mem_cons, not_or] at hm hd
    have : eff src mv dl o st = o := by
      unfold eff; rw [ite_eq_right (fun e => hd.1 e.symm), ite_eq_right (fun e => hm.1 e.symm)]
    rw [List.foldl_cons, this]; exact eff_untouched hm.2 hd.2

/-- What a publish leaves alone it leaves as it was: a skipped item, alias or menu link, and what leads to one, keeps every column. Only a menu link's parent can change, when the publish deletes that parent: the link then hangs under the nearest link above it that stays, or at the top level. -/
theorem what_is_left_alone_stays_as_it_was (rules : MenuRules db.link) (hs : Storable s)
    (r : ConflictResolution) (e : Entity) (h : LeftAlone s r e) :
    let after := apply s.stage_id db (plan_publish s r).steps
    match e with
    | .Item x => after.item x = db.item x
    | .Alias a => after.alias a = db.alias a
    | .MenuLink l => ∀ row, db.link l = some row → ∃ gone parent,
        (∀ p, p ∈ gone ↔ .DeleteMenuLink p ∈ (plan_publish s r).steps)
        ∧ Climbs db.link gone row.parent parent
        ∧ after.link l = some { row with parent := parent } := by
  have hno := skip_writes_nothing s r hs e h
  cases e with
  | Item x =>
    have : ∀ (steps : List PublishStep) (d : Db), (∀ st ∈ steps, st.entity ≠ some (.Item x)) →
        (apply s.stage_id d steps).item x = d.item x := by
      intro steps
      induction steps with
      | nil => intros; rfl
      | cons st rest ih =>
        intro d hd
        rw [apply, List.foldl_cons, ← apply, ih _ fun y hy => hd y (List.mem_cons_of_mem _ hy)]
        have h1 := hd st (List.mem_cons_self ..)
        cases st <;> simp only [applyStep, put] <;> try rfl
        all_goals
          rw [ite_eq_right]
          intro e; subst e; exact h1 rfl
    exact this _ _ hno
  | Alias a =>
    have : ∀ (steps : List PublishStep) (d : Db), (∀ st ∈ steps, st.entity ≠ some (.Alias a)) →
        (apply s.stage_id d steps).alias a = d.alias a := by
      intro steps
      induction steps with
      | nil => intros; rfl
      | cons st rest ih =>
        intro d hd
        rw [apply, List.foldl_cons, ← apply, ih _ fun y hy => hd y (List.mem_cons_of_mem _ hy)]
        have h1 := hd st (List.mem_cons_self ..)
        cases st <;> simp only [applyStep, put] <;> try rfl
        all_goals
          rw [ite_eq_right]
          intro e; subst e; exact h1 rfl
    exact this _ _ hno
  | MenuLink l =>
    intro after row hrow
    have hmv : .MoveMenuLink l ∉ (plan_publish s r).steps := fun hm => hno _ hm rfl
    have hdl : .DeleteMenuLink l ∉ (plan_publish s r).steps := fun hm => hno _ hm rfl
    have hst : ((apply s.stage_id db (plan_publish s r).steps).link l).map (·.stage)
        = some row.stage := by
      rw [link_stage, eff_untouched hmv hdl, hrow]; rfl
    obtain ⟨new, hnew, hstage⟩ := Option.map_eq_some_iff.mp hst
    obtain ⟨q, hq, hpath, hten⟩ := link_columns _ _ _ _ _ hnew
    rw [hrow] at hq; cases hq
    have hrw : ∀ {p}, new.parent = p → some new = some { row with parent := p } := by
      intro p hp
      obtain ⟨_, _, _, _⟩ := new
      simp only at hstage hpath hten hp
      subst hstage hp; rw [← hpath, ← hten]
    rcases steps_eq s r with ⟨_, _, he⟩ | he
    · rw [he] at hnew ⊢
      have h2 : db.link l = some new := hnew
      rw [hrow] at h2; cases h2
      refine ⟨[], row.parent, by simp, ?_, by
        show (apply s.stage_id db (plan_publish s r).steps).link l = _
        rw [he]; exact hrow⟩
      cases row.parent with
      | none => exact .top
      | some p => exact .stop p (by simp)
    · refine ⟨LD s r, new.parent, fun p => ?_, ?_, by rw [hnew]; exact hrw rfl⟩
      · rw [he, dependents_eq]
        simp only [List.mem_append, List.mem_map, PublishStep.DeleteMenuLink.injEq, exists_eq_right,
          reduceCtorEq, and_false, exists_false, false_or, or_false, mem_discards]
        refine ⟨.inr, fun hp => hp.resolve_left fun hp => ?_⟩
        rcases item_steps_only hp with ⟨_, e⟩ | ⟨_, _, e⟩ | ⟨_, e⟩ <;> cases e
      · have hlinks : (apply s.stage_id db ((itemsOf s r).steps ++ ((AD s r).map .DeleteAlias
            ++ (LD s r).map .DeleteMenuLink))).link = (LD s r).foldl delLink db.link := by
          rw [apply_append, apply_append, links_after_deletes, links_untouched, links_untouched]
          · intro st h
            rcases item_steps_only h with ⟨_, rfl⟩ | ⟨_, _, rfl⟩ | ⟨_, rfl⟩ <;> simp
          · intro st h
            obtain ⟨_, _, rfl⟩ := List.mem_map.mp h; simp
        have hsplit : (plan_publish s r).steps = ((itemsOf s r).steps ++ ((AD s r).map .DeleteAlias
            ++ (LD s r).map .DeleteMenuLink)) ++ ((AM s r).map .MoveAlias
              ++ ((LM s r).map PublishStep.MoveMenuLink ++ discards s)) := by
          rw [he, dependents_eq]; simp only [List.append_assoc]
        have hpar : ((apply s.stage_id db (plan_publish s r).steps).link l).map (·.parent)
            = (((LD s r).foldl delLink db.link) l).map (·.parent) := by
          rw [hsplit, apply_append, parents_unmoved, hlinks]
          intro st h x e
          rw [e] at h
          simp [mem_discards] at h
        rw [hnew, Option.map_some] at hpar
        obtain ⟨w, hw, hwp⟩ := Option.map_eq_some_iff.mp hpar.symm
        obtain ⟨q', hq', hc⟩ := parent_after_deletes _ rules hw
        rw [hrow] at hq'; cases hq'
        rw [hwp] at hc; exact hc

end Plan

/-! ## The assumptions are met by a real state

A stage that holds a new page and a menu link to it under a link on Live. -/

/-- The stage of the example. -/
def exampleStage : Uuid := 7

/-- The path of the example's page. -/
def examplePath : String := String.ofList (itemPrefix ++ hyphenated 2)

/-- A site with one Live menu link (id 1) and a stage with a page (id 2) and a
menu link to it (id 3) under the Live one. -/
def exampleDb : Db where
  item := fun i => if i = 2 then some ⟨exampleStage, none⟩ else none
  alias := fun _ => none
  link := fun i =>
    if i = 1 then some ⟨LIVE_STAGE_ID, none, "/", none⟩
    else if i = 3 then some ⟨exampleStage, none, examplePath, some 1⟩ else none

/-- What a publish reads of it. -/
def exampleSnapshot : PublishSnapshot where
  stage_id := exampleStage
  items := [⟨2, 2, 0⟩]
  menu_links := [⟨3, examplePath, some 1, none⟩]
  parents := [⟨1, none, true⟩]

theorem example_reads : Reads exampleDb exampleSnapshot where
  notLive := by decide
  items := by intro i hi; simp [exampleSnapshot] at hi; subst hi; rfl
  liveItems := by intro i hi; cases hi
  aliases := by intro a ha; cases ha
  allAliases := by intro a row ha; cases ha
  links := by intro l hl; simp [exampleSnapshot] at hl; subst hl; rfl
  allLinks := by
    intro id row h hs
    simp only [exampleDb] at h
    split at h
    · cases h; exact absurd hs (by decide)
    · split at h
      · rename_i e; exact ⟨_, List.mem_singleton.mpr rfl, e.symm⟩
      · cases h
  parents := by
    intro p hp; simp [exampleSnapshot] at hp; subst hp
    exact ⟨_, rfl, rfl, fun _ => rfl⟩
  liveAliases := by intro a ha; cases ha
  allLiveAliases := by intro a row x ha; cases ha
  liveLinks := by intro l hl; cases hl
  allLiveLinks := by
    intro id row _ _ h
    rcases h with ⟨_, _, h⟩ | ⟨_, h, _⟩ <;> cases h
  liveRows := by intro x hx; cases hx

theorem example_rules : MenuRules exampleDb.link where
  parent := by
    intro i row p hi hp
    simp only [exampleDb] at hi
    split at hi
    · cases hi; cases hp
    · split at hi
      · cases hi; cases hp; exact ⟨_, rfl, .inl rfl⟩
      · cases hi
  noLoop := by
    -- every link hangs under a smaller id
    have down : ∀ i p, Up exampleDb.link i p → p < i := by
      rintro i p ⟨row, hi, hp⟩
      simp only [exampleDb] at hi
      split at hi
      · cases hi; cases hp
      · split at hi
        · rename_i e; cases hi; cases hp; rw [e]; decide
        · cases hi
    have : ∀ i j, Relation.TransGen (Up exampleDb.link) i j → j < i := by
      intro i j h
      induction h with
      | single h => exact down _ _ h
      | tail _ h ih => exact Nat.lt_trans (down _ _ h) ih
    exact fun i h => Nat.lt_irrefl i (this i i h)

/-- The assumptions of the theorems hold of a real state: a stage with a new page and a menu link to it under a Live one, whose publish moves the page and then the link. -/
theorem the_assumptions_are_met : Reads exampleDb exampleSnapshot
    ∧ ReferenceClosed exampleDb ∧ Storable exampleSnapshot
    ∧ .MoveItem 2 ∈ (plan_publish exampleSnapshot .SkipAll).steps := by
  refine ⟨example_reads, ⟨?_, ?_, example_rules⟩, ?_, ?_⟩
  · intro a row h; cases h
  · intro l row h hs x hx
    simp only [exampleDb] at h
    split at h
    · cases h
      have hn : item_of_path "/" = none := by decide
      rw [show item_of_path _ = none from hn] at hx; cases hx
    · split at h
      · cases h; exact absurd hs (by decide)
      · cases h
  · constructor <;> intro a ha <;>
      first | (cases ha; done) | skip
    all_goals simp [exampleSnapshot] at ha
    all_goals subst ha
    · intro m hm; cases hm
    · intro m hm; simp [exampleSnapshot] at hm; exact fun _ => hm.symm
    · rintro ⟨_, h⟩; cases h
  · decide

/-- An item that a run of steps neither moves nor gives a revision is the row it
was, or gone. -/
theorem item_untouched (src : Uuid) (x : Uuid) : ∀ (steps : List PublishStep) (db : Db)
    (row : ItemRow), .MoveItem x ∉ steps → (∀ v, .PublishRevision x v ∉ steps) →
    (apply src db steps).item x = some row → db.item x = some row
  | [], _, _, _, _, h => h
  | st :: rest, db, row, hm, hp, h => by
    rw [apply, List.foldl_cons, ← apply] at h
    have := item_untouched src x rest _ row (fun e => hm (List.mem_cons_of_mem _ e))
      (fun v e => hp v (List.mem_cons_of_mem _ e)) h
    cases st with
    | MoveItem id =>
      have hne : x ≠ id := fun e => hm (by simp [e])
      simpa [applyStep, put, hne] using this
    | PublishRevision id v =>
      have hne : x ≠ id := fun e => hp v (by simp [e])
      simpa [applyStep, put, hne] using this
    | DeleteItem id =>
      simp only [applyStep, put] at this
      split at this
      · cases this
      · exact this
    | _ => exact this

end Trovato.StagePublish
