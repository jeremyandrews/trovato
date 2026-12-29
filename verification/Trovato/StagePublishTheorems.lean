import Trovato.StagePublish

/-!
# What a stage publish guarantees

Theorems about `Trovato.StagePublish.plan_publish` and `apply`
(`Trovato/StagePublish.lean`). The list in plain words, with what each assumes,
is in `verification/README.md`. The guarantee that joins the plan with the
access decision is in `Trovato/Main.lean`.
-/

namespace Trovato.StagePublish

/-! ## Lists -/

theorem mem_insertOrdered {α : Type} [DecidableEq α] (lt : α → α → Bool) (x y : α) (l : List α) :
    y ∈ insertOrdered lt x l ↔ y = x ∨ y ∈ l := by
  induction l with
  | nil => simp [insertOrdered]
  | cons z zs ih =>
    unfold insertOrdered
    split
    · rename_i h; subst h; simp
    · split
      · simp
      · simp only [List.mem_cons, ih]
        constructor
        · rintro (h | h | h) <;> simp [h]
        · rintro (h | h | h) <;> simp [h]

theorem mem_ordered {α : Type} [DecidableEq α] (lt : α → α → Bool) (y : α) (l : List α) :
    y ∈ ordered lt l ↔ y ∈ l := by
  induction l with
  | nil => simp [ordered]
  | cons x xs ih =>
    have : ordered lt (x :: xs) = insertOrdered lt x (ordered lt xs) := rfl
    rw [this, mem_insertOrdered, ih]; simp

@[simp] theorem mem_sortIds (y : Uuid) (l : List Uuid) : y ∈ sortIds l ↔ y ∈ l :=
  mem_ordered _ y l

theorem lastWhere_some {α : Type} {p : α → Bool} {l : List α} {x : α}
    (h : lastWhere p l = some x) : x ∈ l ∧ p x = true := by
  unfold lastWhere at h
  exact ⟨by simpa using List.mem_of_find?_eq_some h, List.find?_some h⟩

theorem lastWhere_isSome {α : Type} {p : α → Bool} {l : List α} {x : α}
    (hx : x ∈ l) (hp : p x = true) : ∃ y, lastWhere p l = some y := by
  cases h : lastWhere p l with
  | some y => exact ⟨y, rfl⟩
  | none =>
    unfold lastWhere at h
    have := List.find?_eq_none.mp h x (by simpa using hx)
    exact absurd hp this

/-- A list whose elements do not repeat is no longer than one that holds them. -/
theorem length_le_of_nodup {α : Type} [DecidableEq α] :
    ∀ (t l : List α), t.Nodup → (∀ x ∈ t, x ∈ l) → t.length ≤ l.length
  | [], _, _, _ => by simp
  | x :: t, l, hn, hs => by
    have hx : x ∈ l := hs x (by simp)
    have hn' := List.nodup_cons.mp hn
    have ih := length_le_of_nodup t (l.erase x) hn'.2 (fun y hy =>
      (List.mem_erase_of_ne (fun e => hn'.1 (by rw [← e]; exact hy))).mpr (hs y (by simp [hy])))
    have : 0 < l.length := List.length_pos_of_mem hx
    rw [List.length_erase_of_mem hx] at ih
    simp only [List.length_cons]; omega

/-- Where an element stands in two lists put together, when the first does not
hold it. -/
theorem split_right {α : Type} {pre post A B : List α} {x : α}
    (h : pre ++ x :: post = A ++ B) (hx : x ∉ A) :
    ∃ pre', pre = A ++ pre' ∧ B = pre' ++ x :: post := by
  rcases List.append_eq_append_iff.mp h with ⟨c, hA, hB⟩ | ⟨c, hp, hB⟩
  · cases c with
    | nil => exact ⟨[], by simpa using hA.symm, by simpa using hB.symm⟩
    | cons y c =>
      simp only [List.cons_append, List.cons.injEq] at hB
      exact absurd (by rw [hA, hB.1]; simp) hx
  · exact ⟨c, hp, hB⟩

theorem split_left {α : Type} {pre post A B : List α} {x : α}
    (h : pre ++ x :: post = A ++ B) (hx : x ∉ B) :
    ∃ post', A = pre ++ x :: post' := by
  rcases List.append_eq_append_iff.mp h with ⟨c, hA, hB⟩ | ⟨c, hp, hB⟩
  · cases c with
    | nil => exact absurd (by rw [← (show x :: post = B by simpa using hB)]; simp) hx
    | cons y c =>
      simp only [List.cons_append, List.cons.injEq] at hB
      exact ⟨c, by rw [hA, hB.1]⟩
  · exact absurd (by rw [hB]; simp) hx

/-! ## The plan in one form

`plan_publish` plans the dependents once or twice and the items under a set of
skips that may still grow. Both are the same as planning everything under the
final set, which is what the theorems speak of. -/

/-- The conflicts a resolution's own skips hold an item deletion for. -/
def neededOf (s : PublishSnapshot) (r : ConflictResolution) : List ConflictInfo :=
  needed_by_skipped s (skipped_entities (detect_conflicts s) r)

/-- What the first pass takes as skipped. -/
def firstSkipped (s : PublishSnapshot) (r : ConflictResolution) : List Key :=
  skipped_entities (detect_conflicts s ++ neededOf s r) r ++ (neededOf s r).map (·.key)

/-- The references the first pass holds back. -/
def heldOf (s : PublishSnapshot) (r : ConflictResolution) : List ConflictInfo :=
  (plan_dependents s (firstSkipped s r) (plan_items s (firstSkipped s r))).held

/-- What the publish does not write: every conflict the resolution skips and
every item deletion held for one. -/
def unwritten (s : PublishSnapshot) (r : ConflictResolution) : List Key :=
  skipped_entities (detect_conflicts s ++ neededOf s r ++ heldOf s r) r
    ++ (neededOf s r).map (·.key)

theorem mem_skipped_entities {cs : List ConflictInfo} {r : ConflictResolution} {k : Key} :
    k ∈ skipped_entities cs r ↔ ∃ c ∈ cs, c.key = k ∧ r.resolution_for k = some .Skip := by
  simp only [skipped_entities, List.mem_map, List.mem_filter, beq_iff_eq]
  constructor
  · rintro ⟨c, ⟨hc, hr⟩, rfl⟩; exact ⟨c, hc, rfl, hr⟩
  · rintro ⟨c, hc, rfl, hr⟩; exact ⟨c, ⟨hc, hr⟩, rfl⟩

theorem conflicts_eq (s : PublishSnapshot) (r : ConflictResolution) :
    (plan_publish s r).conflicts = detect_conflicts s ++ neededOf s r ++ heldOf s r := by
  unfold plan_publish
  simp only
  split <;> rfl

theorem plan_dependents_held {s : PublishSnapshot} {k : List Key} {items : ItemsPlan}
    {c : ConflictInfo} (h : c ∈ (plan_dependents s k items).held) :
    (∃ a ∈ s.aliases, c = ⟨URL_ALIAS, a.alias, .MissingTarget a.source⟩)
    ∨ ∃ l ∈ s.menu_links, ∃ t, c = ⟨MENU_LINK, uuidText l.id, .MissingTarget t⟩ := by
  simp only [plan_dependents, List.mem_append, List.mem_map, List.mem_filter, left_aliases,
    List.mem_filterMap, left_links] at h
  rcases h with ⟨a, ⟨⟨ha, _⟩, _⟩, rfl⟩ | ⟨l, ⟨hl, _⟩, h⟩
  · exact .inl ⟨a, ha, rfl⟩
  · simp only [Option.map_eq_some_iff] at h
    obtain ⟨t, _, rfl⟩ := h
    exact .inr ⟨l, hl, t, rfl⟩

theorem needed_conflict {s : PublishSnapshot} {k : List Key} {c : ConflictInfo}
    (h : c ∈ needed_by_skipped s k) :
    ∃ item ∈ item_deletions s, needed_rows s k item ≠ []
      ∧ c = ⟨ITEM, uuidText item, .NeededBySkipped (needed_rows s k item)⟩ := by
  simp only [needed_by_skipped, List.mem_filterMap, mem_sortIds] at h
  obtain ⟨item, hi, h⟩ := h
  split at h
  · cases h
  · rename_i hn
    exact ⟨item, hi, by simpa using hn, by simpa using h.symm⟩

theorem ITEM_ne_URL_ALIAS : ITEM ≠ URL_ALIAS := by decide
theorem ITEM_ne_MENU_LINK : ITEM ≠ MENU_LINK := by decide
theorem URL_ALIAS_ne_MENU_LINK : URL_ALIAS ≠ MENU_LINK := by decide

/-- Held references never name an item, so the items are planned alike under
the first set of skips and the last. -/
theorem item_skipped_unwritten (s : PublishSnapshot) (r : ConflictResolution) (id : Uuid) :
    item_skipped (unwritten s r) id = item_skipped (firstSkipped s r) id := by
  rw [Bool.eq_iff_iff]
  simp only [item_skipped, List.contains_iff_mem, unwritten, firstSkipped, List.mem_append,
    mem_skipped_entities]
  constructor
  · rintro (⟨c, (hc | hc), hk, hr⟩ | h)
    · exact .inl ⟨c, hc, hk, hr⟩
    · rcases plan_dependents_held hc with ⟨a, _, rfl⟩ | ⟨l, _, t, rfl⟩
      · exact absurd (congrArg Prod.fst hk).symm ITEM_ne_URL_ALIAS
      · exact absurd (congrArg Prod.fst hk).symm ITEM_ne_MENU_LINK
    · exact .inr h
  · rintro (⟨c, hc, hk, hr⟩ | h)
    · exact .inl ⟨c, .inl hc, hk, hr⟩
    · exact .inr h

theorem plan_items_congr {s : PublishSnapshot} {k k' : List Key}
    (h : ∀ id, item_skipped k id = item_skipped k' id) : plan_items s k = plan_items s k' := by
  simp only [plan_items, moved_items, deleted_items, published_revisions, h]

theorem plan_dependents_congr {s : PublishSnapshot} {k k' : List Key} {items : ItemsPlan}
    (h : ∀ key, k.contains key = k'.contains key) :
    plan_dependents s k items = plan_dependents s k' items := by
  have hitem : item_fate s k items = item_fate s k' items := by
    funext path
    unfold item_fate item_skipped
    cases item_of_path path with
    | none => rfl
    | some x => dsimp only; rw [h]
  have halias : alias_fate s k items = alias_fate s k' items := by
    funext a
    unfold alias_fate alias_skipped
    rw [hitem, h]
  have hfate : menu_link_fate s k items = menu_link_fate s k' items := by
    funext gone l
    unfold menu_link_fate menu_link_skipped unmoved_alias
    rw [hitem, halias, h]
  have hskip : alias_skipped k = alias_skipped k' := funext fun a => h _
  have hlink : menu_link_skipped k = menu_link_skipped k' := funext fun a => h _
  have hitems : item_skipped k = item_skipped k' := funext fun a => h _
  have hstay : links_of_aliases_that_stay s k = links_of_aliases_that_stay s k' := by
    have h1 : staged_alias_stays k = staged_alias_stays k' := by
      funext a; unfold staged_alias_stays; rw [hskip, hitems]
    have h2 : through_kept_live_alias s k = through_kept_live_alias s k' := by
      funext p t; unfold through_kept_live_alias; simp only [h]
    unfold links_of_aliases_that_stay; rw [h1, h2]
  have hgone : deleted_aliases s k = deleted_aliases s k' := by
    funext d
    unfold deleted_aliases cascade_aliases
    rw [hskip]
    rw [show recorded_alias k = recorded_alias k' from funext fun x => by
      cases x with
      | UrlAlias id b => unfold recorded_alias; dsimp only; rw [h]
      | _ => rfl]
  have hlinks : deleted_links s k = deleted_links s k' := by
    funext d
    unfold deleted_links cascade_links cascade_aliases
    rw [hskip, hlink, hstay]
    rw [show recorded_link k = recorded_link k' from funext fun x => by
      cases x with
      | MenuLink id b => unfold recorded_link; dsimp only; rw [h]
      | _ => rfl]
  unfold plan_dependents
  rw [hgone, hlinks, hfate, halias]

/-- The items phase of the plan. -/
def itemsOf (s : PublishSnapshot) (r : ConflictResolution) : ItemsPlan :=
  plan_items s (unwritten s r)

/-- The dependents phase of the plan. -/
def dependentsOf (s : PublishSnapshot) (r : ConflictResolution) : DependentsPlan :=
  plan_dependents s (unwritten s r) (itemsOf s r)

/-- A plan that is not cancelled is its items phase, then its dependents phase, both under the final skips. -/
theorem steps_eq (s : PublishSnapshot) (r : ConflictResolution) :
    (r = .Cancel ∧ (plan_publish s r).conflicts ≠ [] ∧ (plan_publish s r).steps = [])
    ∨ (plan_publish s r).steps = (itemsOf s r).steps ++ (dependentsOf s r).steps := by
  have hitems : itemsOf s r = plan_items s (firstSkipped s r) :=
    plan_items_congr (item_skipped_unwritten s r)
  by_cases hc : r = .Cancel ∧ (plan_publish s r).conflicts ≠ []
  · left
    refine ⟨hc.1, hc.2, ?_⟩
    rw [conflicts_eq] at hc
    show (plan_publish s r).steps = []
    unfold plan_publish
    simp only
    have hc' : r = .Cancel ∧ detect_conflicts s ++ needed_by_skipped s
        (skipped_entities (detect_conflicts s) r) ++ heldOf s r ≠ [] := hc
    simp only [heldOf, firstSkipped, neededOf] at hc'
    rw [ite_eq_left hc']; rfl
  · right
    rw [conflicts_eq] at hc
    simp only [heldOf, firstSkipped, neededOf] at hc
    show (plan_publish s r).steps = _
    rw [dependentsOf, hitems]
    unfold plan_publish
    simp only
    rw [ite_eq_right hc]
    simp only [PublishPlan.steps]
    congr 1
    split
    · rename_i hall
      have hcontains : ∀ key, (firstSkipped s r).contains key = (unwritten s r).contains key := by
        intro key
        rw [Bool.eq_iff_iff]
        constructor
        · intro h
          simp only [List.contains_iff_mem, unwritten, firstSkipped, List.mem_append,
            mem_skipped_entities] at h ⊢
          rcases h with ⟨c, hc, h⟩ | h
          · exact .inl ⟨c, .inl hc, h⟩
          · exact .inr h
        · intro h
          exact List.all_eq_true.mp hall key (List.contains_iff_mem.mp h)
      exact congrArg DependentsPlan.steps (plan_dependents_congr hcontains)
    · rfl

/-! ## What is skipped -/

/-- The publish leaves `k` as it is: the resolution skips a conflict on it, or
it is an item deletion held back for a skipped Live row. -/
def Skipped (s : PublishSnapshot) (r : ConflictResolution) (k : Key) : Prop :=
  ∃ c ∈ (plan_publish s r).conflicts, c.key = k ∧
    (r.resolution_for k = some .Skip ∨ ∃ rows, c.conflict_type = .NeededBySkipped rows)

theorem cross_stage_some {t id : String} {others : List Uuid} {c : ConflictInfo}
    (h : cross_stage t id others = some c) :
    others ≠ [] ∧ c = ⟨t, id, .CrossStage others⟩ := by
  unfold cross_stage at h
  split at h
  · cases h
  · rename_i hn; exact ⟨by simpa using hn, by simpa using h.symm⟩

theorem mem_detect {s : PublishSnapshot} {c : ConflictInfo} :
    c ∈ detect_conflicts s ↔ c ∈ config_cross_stage s ∨ c ∈ config_live_modified s
      ∨ c ∈ alias_cross_stage s ∨ c ∈ item_cross_stage s ∨ c ∈ item_live_modified s
      ∨ c ∈ row_live_modified s ∨ c ∈ revision_cross_stage s ∨ c ∈ revision_live_modified s
      ∨ c ∈ revision_missing s := by
  simp only [detect_conflicts, List.mem_append, or_assoc]

/-! ## Conflicts: complete and sound -/

/-- Another stage holds `touch` as well. -/
def TouchedElsewhere (s : PublishSnapshot) (touch : OtherTouch) : Prop :=
  ∃ o ∈ s.other_stages, o.stage_id ≠ s.stage_id ∧ o.touch = touch

/-- The entity is changed in two stages: this one stages it, deletes it or has a
revision of it pending, and another stage touches the same logical item, the
same path and language, or the same config entity. -/
inductive ChangedInTwoStages (s : PublishSnapshot) : Key → Prop
  | item (i : StagedItem) : i ∈ s.items → TouchedElsewhere s (.ItemGroup i.group) →
      ChangedInTwoStages s (rowKey ITEM i.id)
  | deletion (id : Uuid) (l : LiveItem) : id ∈ item_deletions s → live_item s id = some l →
      TouchedElsewhere s (.ItemGroup l.group) → ChangedInTwoStages s (rowKey ITEM id)
  | revision (p : PendingRevision) : p ∈ s.revisions → TouchedElsewhere s (.ItemGroup p.group) →
      ChangedInTwoStages s (rowKey ITEM p.item)
  | alias (a : StagedAlias) : a ∈ s.aliases → TouchedElsewhere s (.Alias a.alias a.language) →
      ChangedInTwoStages s (URL_ALIAS, a.alias)
  | config (c : StagedConfig) : c ∈ s.config →
      TouchedElsewhere s (.Config c.entity_type c.entity_id) →
      ChangedInTwoStages s (c.entity_type, c.entity_id)

/-- The entity changed on Live after the stage recorded its own change: a
deletion by time with a Live change at or after it; a deletion against a
revision that is not Live's current one, or that would take an alias or menu
link changed or added since; a deletion that would take a translation changed or
added since; an alias or menu link deletion whose Live row is of
another version; a pending revision whose base is not Live's current one; a
config entity with a newer Live revision. -/
inductive ChangedOnLiveSince (s : PublishSnapshot) : Key → Prop
  | byTime (id : Uuid) (deleted_at : Int) (l : LiveItem) :
      .Item id deleted_at none ∈ s.deletions → live_item s id = some l →
      l.changed ≥ deleted_at → ChangedOnLiveSince s (rowKey ITEM id)
  | byRevision (id : Uuid) (deleted_at : Int) (base : Uuid) (l : LiveItem) :
      .Item id deleted_at (some base) ∈ s.deletions → live_item s id = some l →
      (∀ c, live_current s id = some c → c.revision ≠ some base) →
      ChangedOnLiveSince s (rowKey ITEM id)
  | byDependents (id : Uuid) (deleted_at : Int) (base : Uuid) :
      .Item id deleted_at (some base) ∈ s.deletions → based_dependents_changed s id = true →
      ChangedOnLiveSince s (rowKey ITEM id)
  | byTranslation (id : Uuid) (deleted_at : Int) (base : Option Uuid) (t : HostedTranslation) :
      .Item id deleted_at base ∈ s.deletions → t ∈ s.translations → t.original = id →
      t.since_deletion = true → ChangedOnLiveSince s (rowKey ITEM id)
  | row (d : Deletion) (entity : String) (id : Uuid) (base : String) (l : LiveRow) :
      d ∈ s.deletions → based_deletion d = some (entity, id, base) →
      lastWhere (fun r => r.entity_type == entity && r.id == id) s.live.rows = some l →
      l.version ≠ base → ChangedOnLiveSince s (rowKey entity id)
  | revision (p : PendingRevision) (c : LiveCurrent) : p ∈ s.revisions →
      live_current s p.item = some c → c.revision ≠ p.base →
      ChangedOnLiveSince s (rowKey ITEM p.item)
  | config (c : StagedConfig) (staged_at live_changed : Int) : c ∈ s.config →
      c.staged_at = some staged_at →
      live_config s c.entity_type c.entity_id = some live_changed → live_changed > staged_at →
      ChangedOnLiveSince s (c.entity_type, c.entity_id)

theorem mem_other_stages_touching {s : PublishSnapshot} {touch : OtherTouch} {id : Uuid} :
    id ∈ other_stages_touching s touch
      ↔ ∃ o ∈ s.other_stages, o.stage_id ≠ s.stage_id ∧ o.touch = touch ∧ o.stage_id = id := by
  simp only [other_stages_touching, mem_sortIds, List.mem_map, List.mem_filter, Bool.and_eq_true,
    bne_iff_ne, beq_iff_eq, and_assoc]

theorem touched_ne_nil {s : PublishSnapshot} {touch : OtherTouch} :
    other_stages_touching s touch ≠ [] ↔ TouchedElsewhere s touch := by
  constructor
  · intro h
    obtain ⟨id, hid⟩ := List.exists_mem_of_ne_nil _ h
    obtain ⟨o, ho, hne, ht, _⟩ := mem_other_stages_touching.mp hid
    exact ⟨o, ho, hne, ht⟩
  · rintro ⟨o, ho, hne, ht⟩ h
    have := mem_other_stages_touching.mpr ⟨o, ho, hne, ht, rfl⟩
    rw [h] at this; cases this

theorem cross_stage_of {s : PublishSnapshot} {t id : String} {touch : OtherTouch}
    (h : TouchedElsewhere s touch) :
    cross_stage t id (other_stages_touching s touch)
      = some ⟨t, id, .CrossStage (other_stages_touching s touch)⟩ := by
  have := touched_ne_nil.mpr h
  simp [cross_stage, this]

theorem row_modified_iff {s : PublishSnapshot} {entity : String} {id : Uuid} :
    row_modified s entity id = true ↔ ∃ d ∈ s.deletions, ∃ base, ∃ l,
      based_deletion d = some (entity, id, base)
      ∧ lastWhere (fun r => r.entity_type == entity && r.id == id) s.live.rows = some l
      ∧ l.version ≠ base := by
  simp only [row_modified, List.any_eq_true]
  constructor
  · rintro ⟨d, hd, h⟩
    split at h
    · rename_i e i b hb
      simp only [Bool.and_eq_true, beq_iff_eq] at h
      obtain ⟨⟨rfl, rfl⟩, h⟩ := h
      split at h
      · rename_i l hl
        exact ⟨d, hd, b, l, hb, hl, by simpa using h⟩
      · cases h
    · cases h
  · rintro ⟨d, hd, b, l, hb, hl, hv⟩
    exact ⟨d, hd, by simp only [hb, hl]; simpa using hv⟩

/-- Every entity changed in two stages, and every entity changed on Live after it was staged, is among the conflicts the plan reports, with the kind of change it is. -/
theorem every_change_elsewhere_is_reported (s : PublishSnapshot) (r : ConflictResolution)
    (k : Key) :
    (ChangedInTwoStages s k → ∃ others, others ≠ [] ∧
      ⟨k.1, k.2, .CrossStage others⟩ ∈ (plan_publish s r).conflicts)
    ∧ (ChangedOnLiveSince s k → ∃ staged_at live_changed,
      ⟨k.1, k.2, .LiveModified staged_at live_changed⟩ ∈ (plan_publish s r).conflicts) := by
  have detected : ∀ {c}, c ∈ detect_conflicts s → c ∈ (plan_publish s r).conflicts := by
    intro c hc; rw [conflicts_eq]; simp [hc]
  constructor
  · intro h
    cases h with
    | item i hi ht =>
      refine ⟨_, touched_ne_nil.mpr ht, detected (mem_detect.mpr (.inr (.inr (.inr (.inl ?_)))))⟩
      simp only [item_cross_stage, List.mem_append, List.mem_filterMap]
      exact .inl ⟨i, hi, cross_stage_of ht⟩
    | deletion id l hd hl ht =>
      refine ⟨_, touched_ne_nil.mpr ht, detected (mem_detect.mpr (.inr (.inr (.inr (.inl ?_)))))⟩
      simp only [item_cross_stage, List.mem_append, List.mem_filterMap]
      exact .inr ⟨id, hd, by simp only [hl]; exact cross_stage_of ht⟩
    | revision p hp ht =>
      refine ⟨_, touched_ne_nil.mpr ht,
        detected (mem_detect.mpr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ?_))))))))⟩
      simp only [revision_cross_stage, List.mem_filterMap]
      exact ⟨p, hp, cross_stage_of ht⟩
    | alias a ha ht =>
      refine ⟨_, touched_ne_nil.mpr ht, detected (mem_detect.mpr (.inr (.inr (.inl ?_))))⟩
      simp only [alias_cross_stage, List.mem_filterMap]
      exact ⟨(a.alias, a.language), (mem_ordered ..).mpr (List.mem_map.mpr ⟨a, ha, rfl⟩),
        cross_stage_of ht⟩
    | config c hc ht =>
      refine ⟨_, touched_ne_nil.mpr ht, detected (mem_detect.mpr (.inl ?_))⟩
      simp only [config_cross_stage, List.mem_filterMap]
      exact ⟨c, hc, cross_stage_of ht⟩
  · intro h
    have item : ∀ {id at_ base}, Deletion.Item id at_ base ∈ s.deletions →
        item_modified s id at_ base = true →
        ∃ a b, ⟨ITEM, uuidText id, .LiveModified a b⟩ ∈ (plan_publish s r).conflicts := by
      intro id at_ base hd hm
      refine ⟨at_, ((live_item s id).map (·.changed)).getD 0,
        detected (mem_detect.mpr (.inr (.inr (.inr (.inr (.inl ?_))))))⟩
      simp only [item_live_modified, List.mem_filterMap]
      exact ⟨_, hd, by dsimp only; rw [ite_eq_left hm]⟩
    cases h with
    | byTime id at_ l hd hl hc => exact item hd (by
        simp only [item_modified, item_itself_modified, hl, Bool.or_eq_true]
        exact .inl (by simpa using hc))
    | byRevision id at_ base l hd hl hc =>
      refine item hd ?_
      simp only [item_modified, item_itself_modified, hl]
      cases hcur : live_current s id with
      | none => simp
      | some c => simp [hc c hcur]
    | byDependents id at_ base hd hb =>
      refine item hd ?_
      unfold item_modified item_itself_modified
      cases live_item s id <;> simp [hb]
    | byTranslation id at_ base t hd ht ho hs =>
      refine item hd ?_
      simp only [item_modified, translated_since, Bool.or_eq_true, List.any_eq_true]
      exact .inr ⟨t, ht, by simp [ho, hs]⟩
    | row d entity id base l hd hb hl hv =>
      have hm := lastWhere_some hl
      simp only [Bool.and_eq_true, beq_iff_eq] at hm
      refine ⟨0, l.changed, detected (mem_detect.mpr (.inr (.inr (.inr (.inr (.inr (.inl ?_)))))))⟩
      simp only [row_live_modified, List.mem_map, List.mem_filter]
      refine ⟨l, ⟨hm.1, ?_⟩, by simp [rowKey, hm.2.1, hm.2.2]⟩
      rw [hm.2.1, hm.2.2]
      exact row_modified_iff.mpr ⟨d, hd, base, l, hb, hl, hv⟩
    | revision p c hp hc hne =>
      refine ⟨p.staged_at, ((live_item s p.item).map (·.changed)).getD 0,
        detected (mem_detect.mpr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ?_)))))))))⟩
      simp only [revision_live_modified, List.mem_filterMap]
      exact ⟨p, hp, by simp [hc, hne, rowKey]⟩
    | config c staged_at live_changed hc ht hl hgt =>
      refine ⟨staged_at, live_changed, detected (mem_detect.mpr (.inr (.inl ?_)))⟩
      simp only [config_live_modified, List.mem_filterMap]
      exact ⟨c, hc, by simp only [ht, hl]; rw [ite_eq_left hgt]⟩

/-- Nothing is reported without a cause: every cross stage conflict names an entity another stage also touches and those stages only, and every live modified conflict an entity that did change on Live after it was staged. -/
theorem every_reported_change_has_a_cause (s : PublishSnapshot) (r : ConflictResolution)
    (c : ConflictInfo) (hc : c ∈ (plan_publish s r).conflicts) :
    (∀ others, c.conflict_type = .CrossStage others →
      ChangedInTwoStages s c.key ∧ ∀ stage ∈ others, stage ≠ s.stage_id
        ∧ ∃ o ∈ s.other_stages, o.stage_id = stage)
    ∧ (∀ staged_at live_changed, c.conflict_type = .LiveModified staged_at live_changed →
      ChangedOnLiveSince s c.key) := by
  rw [conflicts_eq, List.mem_append, List.mem_append] at hc
  rcases hc with (hc | hc) | hc
  rotate_left
  · obtain ⟨_, _, _, rfl⟩ := needed_conflict hc
    exact ⟨fun _ h => (nomatch h), fun _ _ h => (nomatch h)⟩
  · rcases plan_dependents_held hc with ⟨_, _, rfl⟩ | ⟨_, _, _, rfl⟩ <;>
      exact ⟨fun _ h => (nomatch h), fun _ _ h => (nomatch h)⟩
  have cross : ∀ {t id touch}, cross_stage t id (other_stages_touching s touch) = some c →
      (TouchedElsewhere s touch → ChangedInTwoStages s (t, id)) →
      (∀ others, c.conflict_type = .CrossStage others →
        ChangedInTwoStages s c.key ∧ ∀ stage ∈ others, stage ≠ s.stage_id
          ∧ ∃ o ∈ s.other_stages, o.stage_id = stage)
      ∧ (∀ staged_at live_changed, c.conflict_type = .LiveModified staged_at live_changed →
        ChangedOnLiveSince s c.key) := by
    intro t id touch h hcause
    obtain ⟨hne, rfl⟩ := cross_stage_some h
    refine ⟨fun others ho => ?_, fun _ _ h => (nomatch h)⟩
    cases ho
    refine ⟨hcause (touched_ne_nil.mp hne), fun stage hs => ?_⟩
    obtain ⟨o, ho, hne, _, rfl⟩ := mem_other_stages_touching.mp hs
    exact ⟨hne, o, ho, rfl⟩
  rcases mem_detect.mp hc with h | h | h | h | h | h | h | h | h
  · simp only [config_cross_stage, List.mem_filterMap] at h
    obtain ⟨e, he, h⟩ := h
    exact cross h (.config e he)
  · simp only [config_live_modified, List.mem_filterMap] at h
    obtain ⟨e, he, h⟩ := h
    split at h
    · rename_i a b ha hb
      split at h
      · rename_i hgt
        cases h
        exact ⟨fun _ h => (nomatch h), fun _ _ _ => .config e a b he ha hb hgt⟩
      · cases h
    · cases h
  · simp only [alias_cross_stage, List.mem_filterMap, mem_ordered, List.mem_map] at h
    obtain ⟨_, ⟨a, ha, rfl⟩, h⟩ := h
    exact cross h (.alias a ha)
  · simp only [item_cross_stage, List.mem_append, List.mem_filterMap] at h
    rcases h with ⟨i, hi, h⟩ | ⟨id, hid, h⟩
    · exact cross h (.item i hi)
    · split at h
      · rename_i l hl; exact cross h (.deletion id l hid hl)
      · cases h
  · simp only [item_live_modified, List.mem_filterMap] at h
    obtain ⟨d, hd, h⟩ := h
    cases d with
    | Item id at_ base =>
      simp only at h
      split at h
      · rename_i hm
        cases h
        refine ⟨fun _ h => (nomatch h), fun _ _ _ => ?_⟩
        unfold item_modified at hm
        rw [Bool.or_eq_true] at hm
        rcases hm with hm | hm
        rotate_left
        · simp only [translated_since, List.any_eq_true, Bool.and_eq_true, beq_iff_eq] at hm
          obtain ⟨t, ht, ho, hs⟩ := hm
          exact .byTranslation id at_ base t hd ht ho hs
        unfold item_itself_modified at hm
        split at hm
        · rename_i l b hl
          rw [Bool.or_eq_true] at hm
          rcases hm with hm | hm
          · refine .byRevision id at_ b l hd hl fun c hcur => ?_
            rw [hcur] at hm; simpa using hm
          · exact .byDependents id at_ b hd hm
        · exact .byDependents id at_ _ hd hm
        · rename_i l hl; exact .byTime id at_ l hd hl (by simpa using hm)
        · cases hm
      · cases h
    | _ => cases h
  · simp only [row_live_modified, List.mem_map, List.mem_filter] at h
    obtain ⟨l, ⟨_, hm⟩, rfl⟩ := h
    obtain ⟨d, hd, b, l', hb, hl', hv⟩ := row_modified_iff.mp hm
    exact ⟨fun _ h => (nomatch h), fun _ _ _ => .row d _ _ b l' hd hb hl' hv⟩
  · simp only [revision_cross_stage, List.mem_filterMap] at h
    obtain ⟨p, hp, h⟩ := h
    exact cross h (.revision p hp)
  · simp only [revision_live_modified, List.mem_filterMap] at h
    obtain ⟨p, hp, h⟩ := h
    split at h
    · rename_i cur hcur
      split at h
      · rename_i hne
        cases h
        exact ⟨fun _ h => (nomatch h), fun _ _ _ => .revision p cur hp hcur (by simpa using hne)⟩
      · cases h
    · cases h
  · simp only [revision_missing, List.mem_map] at h
    obtain ⟨_, _, rfl⟩ := h
    exact ⟨fun _ h => (nomatch h), fun _ _ h => (nomatch h)⟩

/-! ## Cancel -/

/-- Cancel with any conflict writes nothing, and only Cancel ever cancels: a plan with conflicts and no resolution chosen has no steps. -/
theorem cancel_writes_nothing (s : PublishSnapshot) :
    ((plan_publish s .Cancel).conflicts ≠ [] → (plan_publish s .Cancel).steps = [])
    ∧ ∀ r conflicts, plan_publish s r = .Cancelled conflicts → r = .Cancel ∧ conflicts ≠ [] := by
  constructor
  · intro h
    rw [conflicts_eq] at h
    simp only [heldOf, firstSkipped, neededOf] at h
    unfold plan_publish
    simp only
    rw [ite_eq_left ⟨trivial, h⟩]; rfl
  · intro r conflicts h
    unfold plan_publish at h
    simp only at h
    split at h
    · rename_i hc; cases h; exact hc
    · cases h

/-! ## What each step is -/

theorem mem_pointsInto {ids : List Uuid} {path : String} :
    pointsInto ids path = true ↔ ∃ x, item_of_path path = some x ∧ x ∈ ids := by
  unfold pointsInto
  cases item_of_path path with
  | none => simp
  | some x => simp

theorem mem_item_skipped {k : List Key} {id : Uuid} :
    item_skipped k id = true ↔ rowKey ITEM id ∈ k := List.contains_iff_mem

theorem mem_moved_items {s : PublishSnapshot} {k : List Key} {id : Uuid} :
    id ∈ moved_items s k ↔ (∃ i ∈ s.items, i.id = id) ∧ rowKey ITEM id ∉ k := by
  simp only [moved_items, mem_sortIds, List.mem_filter, List.mem_map, Bool.not_eq_true',
    ← Bool.not_eq_true, mem_item_skipped]

theorem mem_deleted_items {s : PublishSnapshot} {k : List Key} {id : Uuid} :
    id ∈ deleted_items s k ↔ id ∈ item_deletions s ∧ rowKey ITEM id ∉ k := by
  simp only [deleted_items, mem_sortIds, List.mem_filter, Bool.not_eq_true',
    ← Bool.not_eq_true, mem_item_skipped]

theorem mem_published_revisions {s : PublishSnapshot} {k : List Key} {p : PendingRevision} :
    p ∈ published_revisions s k ↔ p ∈ s.revisions ∧ rowKey ITEM p.item ∉ k
      ∧ (∃ l ∈ s.live.items, l.id = p.item) ∧ p.item ∉ deleted_items s k := by
  simp only [published_revisions, List.mem_filter, Bool.and_eq_true, Bool.not_eq_true',
    ← Bool.not_eq_true, mem_item_skipped, List.any_eq_true, beq_iff_eq, List.contains_iff_mem,
    and_assoc]

/-- The steps of the items phase, by kind. -/
theorem mem_items_steps {s : PublishSnapshot} {k : List Key} {st : PublishStep} :
    st ∈ (plan_items s k).steps ↔
      (∃ id ∈ moved_items s k, st = .MoveItem id)
      ∨ (∃ p ∈ published_revisions s k,
          lastWhere (fun q => q.item == p.item) (published_revisions s k) = some p
          ∧ st = .PublishRevision p.item p.revision)
      ∨ ∃ id ∈ deleted_items s k, st = .DeleteItem id := by
  simp only [plan_items, List.mem_append, List.mem_map, List.mem_filterMap, mem_sortIds,
    Option.map_eq_some_iff, or_assoc]
  constructor
  · rintro (⟨id, h, rfl⟩ | ⟨i, ⟨q, hq, rfl⟩, p, hp, rfl⟩ | ⟨id, h, rfl⟩)
    · exact .inl ⟨id, h, rfl⟩
    · have hm := lastWhere_some hp
      have hi : p.item = q.item := by simpa using hm.2
      exact .inr (.inl ⟨p, hm.1, by rw [hi]; exact hp, by rw [hi]⟩)
    · exact .inr (.inr ⟨id, h, rfl⟩)
  · rintro (⟨id, h, rfl⟩ | ⟨p, hp, hl, rfl⟩ | ⟨id, h, rfl⟩)
    · exact .inl ⟨id, h, rfl⟩
    · exact .inr (.inl ⟨p.item, ⟨p, hp, rfl⟩, p, hl, rfl⟩)
    · exact .inr (.inr ⟨id, h, rfl⟩)

/-- The menu links the dependents phase moves. -/
def movedLinks (s : PublishSnapshot) (k : List Key) (items : ItemsPlan) : List Uuid :=
  moves s (deleted_links s k items.deleted)
    (menu_link_fate s k items (deleted_aliases s k items.deleted))

/-- The aliases the dependents phase moves. -/
def movedAliases (s : PublishSnapshot) (k : List Key) (items : ItemsPlan) : List Uuid :=
  sortIds (((left_aliases s (deleted_aliases s k items.deleted)).filter fun a =>
    alias_fate s k items a == none).map (·.id))

/-- The records the dependents phase drops. -/
def discards (s : PublishSnapshot) : List PublishStep :=
  s.deletions.filterMap fun
    | .Other t id => some (.DiscardDeletion t id)
    | _ => none

theorem dependents_steps_eq (s : PublishSnapshot) (k : List Key) (items : ItemsPlan) :
    (plan_dependents s k items).steps =
      (deleted_aliases s k items.deleted).map .DeleteAlias
        ++ ((deleted_links s k items.deleted).map .DeleteMenuLink
          ++ ((movedAliases s k items).map .MoveAlias
            ++ ((movedLinks s k items).map .MoveMenuLink ++ discards s))) := by
  simp only [plan_dependents, movedAliases, movedLinks, List.append_assoc]; rfl

theorem mem_discards {s : PublishSnapshot} {st : PublishStep} :
    st ∈ discards s ↔ ∃ t id, .Other t id ∈ s.deletions ∧ st = .DiscardDeletion t id := by
  simp only [discards, List.mem_filterMap]
  constructor
  · rintro ⟨d, hd, h⟩
    cases d with
    | Other t id => exact ⟨t, id, hd, by simpa using h.symm⟩
    | _ => cases h
  · rintro ⟨t, id, hd, rfl⟩; exact ⟨_, hd, rfl⟩

theorem mem_movedAliases {s : PublishSnapshot} {k : List Key} {items : ItemsPlan} {id : Uuid} :
    id ∈ movedAliases s k items ↔ ∃ a ∈ s.aliases, a.id = id
      ∧ a.id ∉ deleted_aliases s k items.deleted ∧ alias_fate s k items a = none := by
  simp only [movedAliases, mem_sortIds, List.mem_map, List.mem_filter, left_aliases,
    Bool.not_eq_true', ← Bool.not_eq_true, List.contains_iff_mem, beq_iff_eq]
  constructor
  · rintro ⟨a, ⟨⟨h1, h2⟩, h3⟩, h4⟩; exact ⟨a, h1, h4, h2, h3⟩
  · rintro ⟨a, h1, h4, h2, h3⟩; exact ⟨a, ⟨⟨h1, h2⟩, h3⟩, h4⟩

/-- Whether the stage recorded the deletion of alias `id` itself. -/
def aliasRecorded (s : PublishSnapshot) (id : Uuid) : Prop := ∃ b, .UrlAlias id b ∈ s.deletions
/-- Whether the stage recorded the deletion of menu link `id` itself. -/
def linkRecorded (s : PublishSnapshot) (id : Uuid) : Prop := ∃ b, .MenuLink id b ∈ s.deletions

theorem mem_cascade_aliases {s : PublishSnapshot} {k : List Key} {deleted : List Uuid}
    {a : AliasRef} : a ∈ cascade_aliases s k deleted ↔
      (∃ b ∈ s.live.aliases, pointsInto deleted b.source = true ∧ ⟨b.id, b.tenant, b.alias⟩ = a)
      ∨ ∃ b ∈ s.aliases, pointsInto deleted b.source = true ∧ (URL_ALIAS, b.alias) ∉ k
        ∧ ⟨b.id, b.tenant, b.alias⟩ = a := by
  simp only [cascade_aliases, List.mem_append, List.mem_map, List.mem_filter, Bool.and_eq_true,
    Bool.not_eq_true', ← Bool.not_eq_true, alias_skipped, List.contains_iff_mem, and_assoc]

theorem mem_deleted_aliases {s : PublishSnapshot} {k : List Key} {deleted : List Uuid}
    {id : Uuid} : id ∈ deleted_aliases s k deleted ↔
      ((∃ a ∈ cascade_aliases s k deleted, a.id = id)
        ∨ (aliasRecorded s id ∧ rowKey URL_ALIAS id ∉ k))
      ∧ ∀ a ∈ s.live.aliases, pointsInto (kept_items s deleted) a.source = true → a.id ≠ id := by
  have hrec : (∃ d ∈ s.deletions, recorded_alias k d = some id) ↔ aliasRecorded s id ∧ rowKey URL_ALIAS id ∉ k := by
    constructor
    · rintro ⟨d, hd, h⟩
      cases d with
      | UrlAlias i b =>
        simp only [recorded_alias] at h
        split at h
        · cases h
        · rename_i hn; cases h; exact ⟨⟨b, hd⟩, by simpa [List.contains_iff_mem] using hn⟩
      | _ => cases h
    · rintro ⟨⟨b, hd⟩, hn⟩
      refine ⟨_, hd, ?_⟩
      have : ¬ k.contains (rowKey URL_ALIAS id) = true := by
        simpa [List.contains_iff_mem] using hn
      unfold recorded_alias; dsimp only; rw [ite_eq_right this]
  simp only [deleted_aliases, mem_sortIds, List.mem_filter, List.mem_append, List.mem_map,
    List.mem_filterMap, hrec, kept_alias_rows, Bool.not_eq_true', ← Bool.not_eq_true,
    List.any_eq_true, beq_iff_eq, not_exists, not_and, and_imp, ne_eq]

/-- The taking of a menu link, as a proposition. -/
theorem link_taken_iff {aliases : List AliasRef} {deleted : List Uuid} {path : String}
    {tenant : Option Uuid} : link_taken aliases deleted path tenant = true ↔
      (∃ x, item_of_path path = some x ∧ x ∈ deleted)
      ∨ (item_of_path path = none
        ∧ ∃ a ∈ aliases, a.alias = path ∧ same_site a.tenant tenant = true) := by
  simp only [link_taken, Bool.or_eq_true, mem_pointsInto, Bool.and_eq_true, through_alias,
    Option.isNone_iff_eq_none, List.any_eq_true, beq_iff_eq]

theorem mem_cascade_links {s : PublishSnapshot} {k : List Key} {deleted : List Uuid}
    {id : Uuid} : id ∈ cascade_links s k deleted ↔
      (∃ l ∈ s.live.menu_links, link_taken (cascade_aliases s k deleted) deleted l.path l.tenant
        = true ∧ l.id = id)
      ∨ ∃ l ∈ s.menu_links, rowKey MENU_LINK l.id ∉ k
        ∧ link_taken (cascade_aliases s k deleted) deleted l.path l.tenant = true ∧ l.id = id := by
  simp only [cascade_links, List.mem_append, List.mem_map, List.mem_filter, Bool.and_eq_true,
    Bool.not_eq_true', ← Bool.not_eq_true, menu_link_skipped, List.contains_iff_mem, and_assoc]

theorem mem_kept_links {s : PublishSnapshot} {kept : List Uuid} {id : Uuid} :
    id ∈ kept_links s kept ↔ ∃ l ∈ s.live.menu_links, l.id = id ∧
      ((∃ x, item_of_path l.path = some x ∧ x ∈ kept)
      ∨ (item_of_path l.path = none ∧ ∃ a ∈ s.live.aliases, pointsInto kept a.source = true
        ∧ a.alias = l.path ∧ same_site a.tenant l.tenant = true)) := by
  simp only [kept_links, kept_alias_rows, List.mem_map, List.mem_filter, Bool.or_eq_true,
    mem_pointsInto, Bool.and_eq_true, through_alias, Option.isNone_iff_eq_none, List.any_eq_true,
    beq_iff_eq, and_assoc]
  constructor
  · rintro ⟨l, h1, h2, h3⟩; exact ⟨l, h1, h3, h2⟩
  · rintro ⟨l, h1, h3, h2⟩; exact ⟨l, h1, h2, h3⟩

theorem mem_deleted_links {s : PublishSnapshot} {k : List Key} {deleted : List Uuid}
    {id : Uuid} : id ∈ deleted_links s k deleted ↔
      ((id ∈ cascade_links s k deleted ∧ id ∉ links_of_aliases_that_stay s k)
        ∨ (linkRecorded s id ∧ rowKey MENU_LINK id ∉ k))
      ∧ id ∉ kept_links s (kept_items s deleted) := by
  have hrec : (∃ d ∈ s.deletions, recorded_link k d = some id) ↔ linkRecorded s id ∧ rowKey MENU_LINK id ∉ k := by
    constructor
    · rintro ⟨d, hd, h⟩
      cases d with
      | MenuLink i b =>
        simp only [recorded_link] at h
        split at h
        · cases h
        · rename_i hn; cases h; exact ⟨⟨b, hd⟩, by simpa [List.contains_iff_mem] using hn⟩
      | _ => cases h
    · rintro ⟨⟨b, hd⟩, hn⟩
      refine ⟨_, hd, ?_⟩
      have : ¬ k.contains (rowKey MENU_LINK id) = true := by
        simpa [List.contains_iff_mem] using hn
      unfold recorded_link; dsimp only; rw [ite_eq_right this]
  simp only [deleted_links, mem_sortIds, List.mem_filter, List.mem_append, List.mem_filterMap,
    hrec, Bool.not_eq_true', ← Bool.not_eq_true, List.contains_iff_mem]

theorem mem_kept_items {s : PublishSnapshot} {deleted : List Uuid} {id : Uuid} :
    id ∈ kept_items s deleted ↔ id ∈ item_deletions s ∧ id ∉ deleted := by
  simp only [kept_items, List.mem_filter, Bool.not_eq_true', ← Bool.not_eq_true,
    List.contains_iff_mem]

/-! ### The rounds that move menu links -/

theorem can_move_mono {s : PublishSnapshot} {gone a b : List Uuid} {id : Uuid}
    (hab : ∀ x ∈ a, x ∈ b) (h : can_move s gone a id = true) : can_move s gone b id = true := by
  unfold can_move at h ⊢
  split
  · rename_i he; rw [he] at h; exact h
  · rename_i l he
    rw [he] at h
    simp only at h ⊢
    split <;> rename_i ha <;> rw [ha] at h <;> simp only at h ⊢
    · exact List.contains_iff_mem.mpr (hab _ (List.contains_iff_mem.mp h))
    · exact h

/-- What the rounds add: links among the candidates, each able to move once the
ones before it have. -/
theorem move_rounds_spec (s : PublishSnapshot) (gone candidates : List Uuid) :
    ∀ (n : Nat) (moved : List Uuid), ∃ rest, move_rounds s gone candidates n moved = moved ++ rest
      ∧ (∀ x ∈ rest, x ∈ candidates)
      ∧ ∀ pre x post, rest = pre ++ x :: post → can_move s gone (moved ++ pre) x = true
  | 0, moved => ⟨[], by simp [move_rounds], by simp, by simp⟩
  | n + 1, moved => by
    unfold move_rounds
    simp only
    split
    · exact ⟨[], by simp, by simp, by simp⟩
    · obtain ⟨rest, he, hm, ho⟩ := move_rounds_spec s gone candidates n
        (moved ++ candidates.filter fun id => !moved.contains id && can_move s gone moved id)
      refine ⟨candidates.filter (fun id => !moved.contains id && can_move s gone moved id) ++ rest,
        by rw [he, List.append_assoc], ?_, ?_⟩
      · intro x hx
        rcases List.mem_append.mp hx with hx | hx
        · exact (List.mem_filter.mp hx).1
        · exact hm x hx
      · intro pre x post h
        by_cases hx : x ∈ candidates.filter fun id =>
            !moved.contains id && can_move s gone moved id
        · have := (List.mem_filter.mp hx).2
          simp only [Bool.and_eq_true] at this
          exact can_move_mono (fun y hy => by simp [hy]) this.2
        · obtain ⟨pre', hp, hr⟩ := split_right h.symm hx
          rw [hp, ← List.append_assoc]
          exact ho pre' x post hr

theorem mem_movedLinks {s : PublishSnapshot} {k : List Key} {items : ItemsPlan} {id : Uuid}
    (h : id ∈ movedLinks s k items) : ∃ l ∈ s.menu_links, l.id = id
      ∧ id ∉ deleted_links s k items.deleted
      ∧ menu_link_fate s k items (deleted_aliases s k items.deleted) l = none := by
  unfold movedLinks moves at h
  simp only at h
  obtain ⟨rest, he, hm, _⟩ := move_rounds_spec s (deleted_links s k items.deleted)
    (sortIds (((left_links s (deleted_links s k items.deleted)).filter fun l =>
      menu_link_fate s k items (deleted_aliases s k items.deleted) l == none).map (·.id)))
    ((sortIds (((left_links s (deleted_links s k items.deleted)).filter fun l =>
      menu_link_fate s k items (deleted_aliases s k items.deleted) l == none).map (·.id))).length
        + 1) []
  rw [he] at h
  have := hm id (by simpa using h)
  simp only [mem_sortIds, List.mem_map, List.mem_filter, left_links, Bool.not_eq_true',
    ← Bool.not_eq_true, List.contains_iff_mem, beq_iff_eq] at this
  obtain ⟨l, ⟨⟨h1, h2⟩, h3⟩, rfl⟩ := this
  exact ⟨l, h1, rfl, h2, h3⟩

/-- Each menu link that moves can, once the ones before it have. -/
theorem movedLinks_order {s : PublishSnapshot} {k : List Key} {items : ItemsPlan}
    {pre post : List Uuid} {id : Uuid} (h : movedLinks s k items = pre ++ id :: post) :
    can_move s (deleted_links s k items.deleted) pre id = true := by
  unfold movedLinks moves at h
  simp only at h
  obtain ⟨rest, he, _, ho⟩ := move_rounds_spec s (deleted_links s k items.deleted)
    (sortIds (((left_links s (deleted_links s k items.deleted)).filter fun l =>
      menu_link_fate s k items (deleted_aliases s k items.deleted) l == none).map (·.id)))
    ((sortIds (((left_links s (deleted_links s k items.deleted)).filter fun l =>
      menu_link_fate s k items (deleted_aliases s k items.deleted) l == none).map (·.id))).length
        + 1) []
  rw [he] at h
  simpa using ho pre id post (by simpa using h)

/-! ### The steps of the whole plan, by kind -/

section Steps
variable {s : PublishSnapshot} {r : ConflictResolution}

theorem mem_steps {st : PublishStep} (h : st ∈ (plan_publish s r).steps) :
    st ∈ (itemsOf s r).steps ∨ st ∈ (dependentsOf s r).steps := by
  rcases steps_eq s r with ⟨_, _, he⟩ | he
  · rw [he] at h; cases h
  · rw [he] at h; exact List.mem_append.mp h

theorem step_cases {st : PublishStep} (h : st ∈ (plan_publish s r).steps) :
    (∃ id ∈ moved_items s (unwritten s r), st = .MoveItem id)
    ∨ (∃ p ∈ published_revisions s (unwritten s r), st = .PublishRevision p.item p.revision)
    ∨ (∃ id ∈ deleted_items s (unwritten s r), st = .DeleteItem id)
    ∨ (∃ id ∈ deleted_aliases s (unwritten s r) (deleted_items s (unwritten s r)),
        st = .DeleteAlias id)
    ∨ (∃ id ∈ deleted_links s (unwritten s r) (deleted_items s (unwritten s r)),
        st = .DeleteMenuLink id)
    ∨ (∃ id ∈ movedAliases s (unwritten s r) (itemsOf s r), st = .MoveAlias id)
    ∨ (∃ id ∈ movedLinks s (unwritten s r) (itemsOf s r), st = .MoveMenuLink id)
    ∨ (∃ t id, .Other t id ∈ s.deletions ∧ st = .DiscardDeletion t id) := by
  rcases mem_steps h with h | h
  · rcases mem_items_steps.mp h with h | ⟨p, hp, _, rfl⟩ | h
    · exact .inl h
    · exact .inr (.inl ⟨p, hp, rfl⟩)
    · exact .inr (.inr (.inl h))
  · rw [dependentsOf, dependents_steps_eq] at h
    simp only [List.mem_append, List.mem_map, mem_discards] at h
    rcases h with ⟨i, hi, rfl⟩ | ⟨i, hi, rfl⟩ | ⟨i, hi, rfl⟩ | ⟨i, hi, rfl⟩ | h
    · exact .inr (.inr (.inr (.inl ⟨i, hi, rfl⟩)))
    · exact .inr (.inr (.inr (.inr (.inl ⟨i, hi, rfl⟩))))
    · exact .inr (.inr (.inr (.inr (.inr (.inl ⟨i, hi, rfl⟩)))))
    · exact .inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨i, hi, rfl⟩))))))
    · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr h))))))

theorem moveItem_mem {id : Uuid} (h : .MoveItem id ∈ (plan_publish s r).steps) :
    id ∈ moved_items s (unwritten s r) := by
  rcases step_cases h with ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩
    | ⟨_, h, e⟩ | ⟨_, _, _, e⟩ <;> cases e
  exact h

theorem revision_mem {id rev : Uuid} (h : .PublishRevision id rev ∈ (plan_publish s r).steps) :
    ∃ p ∈ published_revisions s (unwritten s r), p.item = id ∧ p.revision = rev := by
  rcases step_cases h with ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩
    | ⟨_, h, e⟩ | ⟨_, _, _, e⟩ <;> cases e
  exact ⟨_, ‹_ ∈ published_revisions _ _›, rfl, rfl⟩

theorem deleteItem_mem {id : Uuid} (h : .DeleteItem id ∈ (plan_publish s r).steps) :
    id ∈ deleted_items s (unwritten s r) := by
  rcases step_cases h with ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩
    | ⟨_, h, e⟩ | ⟨_, _, _, e⟩ <;> cases e
  exact h

theorem deleteAlias_mem {id : Uuid} (h : .DeleteAlias id ∈ (plan_publish s r).steps) :
    id ∈ deleted_aliases s (unwritten s r) (deleted_items s (unwritten s r)) := by
  rcases step_cases h with ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩
    | ⟨_, h, e⟩ | ⟨_, _, _, e⟩ <;> cases e
  exact h

theorem deleteMenuLink_mem {id : Uuid} (h : .DeleteMenuLink id ∈ (plan_publish s r).steps) :
    id ∈ deleted_links s (unwritten s r) (deleted_items s (unwritten s r)) := by
  rcases step_cases h with ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩
    | ⟨_, h, e⟩ | ⟨_, _, _, e⟩ <;> cases e
  exact h

theorem moveAlias_mem {id : Uuid} (h : .MoveAlias id ∈ (plan_publish s r).steps) :
    id ∈ movedAliases s (unwritten s r) (itemsOf s r) := by
  rcases step_cases h with ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩
    | ⟨_, h, e⟩ | ⟨_, _, _, e⟩ <;> cases e
  exact h

theorem moveMenuLink_mem {id : Uuid} (h : .MoveMenuLink id ∈ (plan_publish s r).steps) :
    id ∈ movedLinks s (unwritten s r) (itemsOf s r) := by
  rcases step_cases h with ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩ | ⟨_, h, e⟩
    | ⟨_, h, e⟩ | ⟨_, _, _, e⟩ <;> cases e
  exact h

/-- When the plan writes anything, its item deletions are exactly those not
skipped. -/
theorem deleteItem_of_step {st : PublishStep} (h : st ∈ (plan_publish s r).steps) {id : Uuid}
    (hd : id ∈ deleted_items s (unwritten s r)) : .DeleteItem id ∈ (plan_publish s r).steps := by
  rcases steps_eq s r with ⟨_, _, he⟩ | he
  · rw [he] at h; cases h
  · rw [he]
    exact List.mem_append_left _ (mem_items_steps.mpr (.inr (.inr ⟨id, hd, rfl⟩)))

end Steps

/-! ## Order of the phases -/

/-- Steps run in phase order: every item is written before any alias or menu link. -/
theorem steps_run_in_phase_order (s : PublishSnapshot) (r : ConflictResolution) :
    (plan_publish s r).steps.Pairwise fun a b => a.phase ≤ b.phase := by
  rcases steps_eq s r with ⟨_, _, he⟩ | he
  · rw [he]; exact List.Pairwise.nil
  · have hi : ∀ st ∈ (itemsOf s r).steps, st.phase = itemPhase := by
      intro st h
      rcases mem_items_steps.mp h with ⟨_, _, rfl⟩ | ⟨_, _, _, rfl⟩ | ⟨_, _, rfl⟩ <;> rfl
    have hd : ∀ st ∈ (dependentsOf s r).steps, st.phase = dependentPhase := by
      intro st h
      rw [dependentsOf, dependents_steps_eq] at h
      simp only [List.mem_append, List.mem_map, mem_discards] at h
      rcases h with ⟨_, _, rfl⟩ | ⟨_, _, rfl⟩ | ⟨_, _, rfl⟩ | ⟨_, _, rfl⟩ | ⟨_, _, _, rfl⟩ <;> rfl
    have same : ∀ (l : List PublishStep) n, (∀ st ∈ l, st.phase = n) →
        l.Pairwise fun a b => a.phase ≤ b.phase := by
      intro l n h
      exact List.Pairwise.imp_of_mem (R := fun _ _ => True)
        (fun ha hb _ => by rw [h _ ha, h _ hb]; exact Nat.le_refl n) (List.pairwise_of_forall fun _ _ => trivial)
    rw [he, List.pairwise_append]
    exact ⟨same _ _ hi, same _ _ hd, fun a ha b hb => by
      rw [hi a ha, hd b hb]; decide⟩

/-! ## Containment -/

/-- `path` names an item that `steps` delete. -/
def NamesDeleted (steps : List PublishStep) (path : String) : Prop :=
  ∃ x, item_of_path path = some x ∧ .DeleteItem x ∈ steps

/-- `path` is an alias of an item that `steps` delete, on Live or on the stage. -/
def AliasOfDeleted (s : PublishSnapshot) (steps : List PublishStep) (path : String) : Prop :=
  (∃ a ∈ s.live.aliases, a.alias = path ∧ NamesDeleted steps a.source)
    ∨ ∃ a ∈ s.aliases, a.alias = path ∧ NamesDeleted steps a.source

/-- What a step may name: something the stage holds or recorded, or an alias or
menu link of an item the same plan deletes. -/
def OfTheStage (s : PublishSnapshot) (steps : List PublishStep) : PublishStep → Prop
  | .MoveItem id => ∃ i ∈ s.items, i.id = id
  | .PublishRevision item revision => ∃ p ∈ s.revisions, p.item = item ∧ p.revision = revision
  | .DeleteItem id => id ∈ item_deletions s
  | .MoveAlias id => ∃ a ∈ s.aliases, a.id = id
  | .MoveMenuLink id => ∃ l ∈ s.menu_links, l.id = id
  | .DeleteAlias id => aliasRecorded s id
      ∨ (∃ a ∈ s.live.aliases, a.id = id ∧ NamesDeleted steps a.source)
      ∨ ∃ a ∈ s.aliases, a.id = id ∧ NamesDeleted steps a.source
  | .DeleteMenuLink id => linkRecorded s id
      ∨ (∃ l ∈ s.live.menu_links, l.id = id
          ∧ (NamesDeleted steps l.path ∨ AliasOfDeleted s steps l.path))
      ∨ ∃ l ∈ s.menu_links, l.id = id
          ∧ (NamesDeleted steps l.path ∨ AliasOfDeleted s steps l.path)
  | .DiscardDeletion t id => .Other t id ∈ s.deletions
  | .PublishConfig .. | .PublishCategory _ => False

/-- The plan names only entities of the stage being published: a row it holds, a deletion or revision it recorded, or an alias or menu link of an item the same plan deletes. -/
theorem the_plan_names_only_the_stage (s : PublishSnapshot) (r : ConflictResolution)
    (st : PublishStep) (h : st ∈ (plan_publish s r).steps) :
    OfTheStage s (plan_publish s r).steps st := by
  have names : ∀ {path}, (∃ x, item_of_path path = some x
      ∧ x ∈ deleted_items s (unwritten s r)) → NamesDeleted (plan_publish s r).steps path :=
    fun ⟨x, hx, hd⟩ => ⟨x, hx, deleteItem_of_step h hd⟩
  have taken : ∀ {path tenant}, link_taken (cascade_aliases s (unwritten s r)
      (deleted_items s (unwritten s r))) (deleted_items s (unwritten s r)) path tenant = true →
      NamesDeleted (plan_publish s r).steps path
        ∨ AliasOfDeleted s (plan_publish s r).steps path := by
    intro path tenant ht
    rcases link_taken_iff.mp ht with ht | ⟨_, a, ha, hp, _⟩
    · exact .inl (names ht)
    · rcases mem_cascade_aliases.mp ha with ⟨b, hb, hs, rfl⟩ | ⟨b, hb, hs, _, rfl⟩
      · exact .inr (.inl ⟨b, hb, hp, names (mem_pointsInto.mp hs)⟩)
      · exact .inr (.inr ⟨b, hb, hp, names (mem_pointsInto.mp hs)⟩)
  rcases step_cases h with ⟨id, hm, rfl⟩ | ⟨p, hm, rfl⟩ | ⟨id, hm, rfl⟩ | ⟨id, hm, rfl⟩
    | ⟨id, hm, rfl⟩ | ⟨id, hm, rfl⟩ | ⟨id, hm, rfl⟩ | ⟨t, id, hm, rfl⟩
  · exact (mem_moved_items.mp hm).1
  · exact ⟨p, (mem_published_revisions.mp hm).1, rfl, rfl⟩
  · exact (mem_deleted_items.mp hm).1
  · rcases (mem_deleted_aliases.mp hm).1 with ⟨a, ha, rfl⟩ | ⟨hrec, _⟩
    · rcases mem_cascade_aliases.mp ha with ⟨b, hb, hs, rfl⟩ | ⟨b, hb, hs, _, rfl⟩
      · exact .inr (.inl ⟨b, hb, rfl, names (mem_pointsInto.mp hs)⟩)
      · exact .inr (.inr ⟨b, hb, rfl, names (mem_pointsInto.mp hs)⟩)
    · exact .inl hrec
  · rcases (mem_deleted_links.mp hm).1 with ⟨hc, _⟩ | ⟨hrec, _⟩
    · rcases mem_cascade_links.mp hc with ⟨l, hl, ht, rfl⟩ | ⟨l, hl, _, ht, rfl⟩
      · exact .inr (.inl ⟨l, hl, rfl, taken ht⟩)
      · exact .inr (.inr ⟨l, hl, rfl, taken ht⟩)
    · exact .inl hrec
  · obtain ⟨a, ha, rfl, _⟩ := mem_movedAliases.mp hm; exact ⟨a, ha, rfl⟩
  · obtain ⟨l, hl, rfl, _⟩ := mem_movedLinks hm; exact ⟨l, hl, rfl⟩
  · exact hm

/-! ## Skip -/

/-- What a database guarantees of the snapshot the plan reads, as far as the
skip theorem needs it.

- An alias or menu link row is on one stage, so none is both staged and on Live
  (`stage_id` is a column of the row; ids compared as the text a key holds).
- A row is read once, by its primary key.
- An alias path starts with a slash (`url_alias::normalize_path`), so the key of
  a staged alias, its path, is never the id of a Live one.
- The stage records a deletion only of a row on Live; its own rows it deletes
  outright (`stage/undo.rs`, the one writer of `stage_deletion` for aliases and
  menu links). -/
structure Storable (s : PublishSnapshot) : Prop where
  aliasOnce : ∀ a ∈ s.aliases, ∀ b ∈ s.live.aliases, a.id ≠ b.id
  linkOnce : ∀ l ∈ s.menu_links, ∀ m ∈ s.live.menu_links, uuidText l.id ≠ uuidText m.id
  aliasIds : ∀ a ∈ s.aliases, ∀ b ∈ s.aliases, a.id = b.id → a = b
  linkIds : ∀ l ∈ s.menu_links, ∀ m ∈ s.menu_links, l.id = m.id → l = m
  slash : ∀ a ∈ s.aliases, a.alias.toList.head? = some '/'
  aliasRecord : ∀ a ∈ s.aliases, ¬ aliasRecorded s a.id
  linkRecord : ∀ l ∈ s.menu_links, ¬ linkRecorded s l.id

/-- What a step writes. -/
inductive Entity where
  | Item (id : Uuid) | Alias (id : Uuid) | MenuLink (id : Uuid)
  deriving DecidableEq

/-- The item, alias or menu link a step writes. -/
def PublishStep.entity : PublishStep → Option Entity
  | .MoveItem id | .DeleteItem id | .PublishRevision id _ => some (.Item id)
  | .MoveAlias id | .DeleteAlias id => some (.Alias id)
  | .MoveMenuLink id | .DeleteMenuLink id => some (.MenuLink id)
  | _ => none

/-- `path` names an item the publish leaves as it is. -/
def NamesSkipped (s : PublishSnapshot) (r : ConflictResolution) (path : String) : Prop :=
  ∃ x, item_of_path path = some x ∧ Skipped s r (rowKey ITEM x)

/-- `path` names an item the stage deletes and the publish leaves on Live. -/
def NamesKept (s : PublishSnapshot) (r : ConflictResolution) (path : String) : Prop :=
  ∃ x, item_of_path path = some x ∧ x ∈ item_deletions s ∧ Skipped s r (rowKey ITEM x)

/-- What a publish leaves alone: a skipped entity, and what leads to one. A
staged alias or menu link leads to an item by its path, and a staged menu link
to a staged alias by its text. A Live one belongs to a skipped item when it is
the item's deletion that is skipped; where the stage only edits the item, its
aliases and menu links are changes of their own. -/
inductive LeftAlone (s : PublishSnapshot) (r : ConflictResolution) : Entity → Prop
  | item (x : Uuid) : Skipped s r (rowKey ITEM x) → LeftAlone s r (.Item x)
  | stagedAlias (a : StagedAlias) : a ∈ s.aliases →
      Skipped s r (URL_ALIAS, a.alias) ∨ NamesSkipped s r a.source → LeftAlone s r (.Alias a.id)
  | liveAlias (a : LiveAlias) : a ∈ s.live.aliases →
      Skipped s r (rowKey URL_ALIAS a.id) ∨ NamesKept s r a.source → LeftAlone s r (.Alias a.id)
  | stagedLink (l : StagedMenuLink) : l ∈ s.menu_links →
      Skipped s r (rowKey MENU_LINK l.id) ∨ NamesSkipped s r l.path →
      LeftAlone s r (.MenuLink l.id)
  | stagedLinkThrough (l : StagedMenuLink) (a : StagedAlias) : l ∈ s.menu_links →
      a ∈ s.aliases → a.alias = l.path → same_site a.tenant l.tenant = true →
      item_of_path l.path = none →
      Skipped s r (URL_ALIAS, a.alias) ∨ NamesSkipped s r a.source →
      LeftAlone s r (.MenuLink l.id)
  | liveLink (l : LiveMenuLink) : l ∈ s.live.menu_links →
      Skipped s r (rowKey MENU_LINK l.id) ∨ NamesKept s r l.path →
      LeftAlone s r (.MenuLink l.id)
  | liveLinkThrough (l : LiveMenuLink) (a : LiveAlias) : l ∈ s.live.menu_links →
      a ∈ s.live.aliases → a.alias = l.path → same_site a.tenant l.tenant = true →
      item_of_path l.path = none → NamesKept s r a.source →
      LeftAlone s r (.MenuLink l.id)

theorem detect_not_needed {s : PublishSnapshot} {c : ConflictInfo} (h : c ∈ detect_conflicts s)
    (rows : List String) : c.conflict_type ≠ .NeededBySkipped rows := by
  intro he
  have cross : ∀ {t id others}, cross_stage t id others = some c → False := by
    intro t id others h
    obtain ⟨_, rfl⟩ := cross_stage_some h; cases he
  rcases mem_detect.mp h with h | h | h | h | h | h | h | h | h
  · simp only [config_cross_stage, List.mem_filterMap] at h; obtain ⟨_, _, h⟩ := h; exact cross h
  · simp only [config_live_modified, List.mem_filterMap] at h
    obtain ⟨_, _, h⟩ := h
    repeat' split at h
    all_goals first | (cases h; cases he; done) | cases h
  · simp only [alias_cross_stage, List.mem_filterMap] at h; obtain ⟨_, _, h⟩ := h; exact cross h
  · simp only [item_cross_stage, List.mem_append, List.mem_filterMap] at h
    rcases h with ⟨_, _, h⟩ | ⟨_, _, h⟩
    · exact cross h
    · split at h
      · exact cross h
      · cases h
  · simp only [item_live_modified, List.mem_filterMap] at h
    obtain ⟨d, _, h⟩ := h
    cases d <;> simp only at h
    · split at h
      · cases h; cases he
      · cases h
    all_goals cases h
  · simp only [row_live_modified, List.mem_map] at h; obtain ⟨_, _, rfl⟩ := h; cases he
  · simp only [revision_cross_stage, List.mem_filterMap] at h; obtain ⟨_, _, h⟩ := h; exact cross h
  · simp only [revision_live_modified, List.mem_filterMap] at h
    obtain ⟨_, _, h⟩ := h
    repeat' split at h
    all_goals first | (cases h; cases he; done) | cases h
  · simp only [revision_missing, List.mem_map] at h; obtain ⟨_, _, rfl⟩ := h; cases he

/-- The keys the plan works with are the entities it leaves as they are. -/
theorem mem_unwritten {s : PublishSnapshot} {r : ConflictResolution} {k : Key} :
    k ∈ unwritten s r ↔ Skipped s r k := by
  simp only [unwritten, List.mem_append, mem_skipped_entities, List.mem_map, Skipped, conflicts_eq]
  constructor
  · rintro (⟨c, hc, hk, hr⟩ | ⟨c, hc, hk⟩)
    · exact ⟨c, hc, hk, .inl hr⟩
    · obtain ⟨_, _, _, he⟩ := needed_conflict hc
      exact ⟨c, .inl (.inr hc), hk, .inr ⟨_, by rw [he]⟩⟩
  · rintro ⟨c, hc, hk, hr | ⟨rows, hr⟩⟩
    · exact .inl ⟨c, hc, hk, hr⟩
    · rcases hc with (hc | hc) | hc
      · exact absurd hr (detect_not_needed hc rows)
      · exact .inr ⟨c, hc, hk⟩
      · rcases plan_dependents_held hc with ⟨_, _, rfl⟩ | ⟨_, _, _, rfl⟩ <;> cases hr

theorem hexChar_ne_slash (d : Nat) : hexChar d ≠ '/' := by
  unfold hexChar
  by_cases h : d < 16
  · have : ∀ e < 16, "0123456789abcdef".toList.getD e '0' ≠ '/' := by decide
    exact this d h
  · have hl : "0123456789abcdef".toList.length = 16 := by decide
    rw [List.getD_eq_getElem?_getD, List.getElem?_eq_none (by omega)]
    decide

theorem uuidText_head (id : Uuid) : (uuidText id).toList.head? ≠ some '/' := by
  have : (uuidText id).toList.head? = some (hexChar (id / 2 ^ 96 / 268435456 % 16)) := by
    simp only [uuidText, String.toList_ofList, hyphenated, simple, hexWord]
    rfl
  rw [this]
  exact fun h => hexChar_ne_slash _ (Option.some.inj h)

/-- A skipped Live alias row is one the resolution skips of the snapshot's own
conflicts, which is what decides the deletions held for it. -/
theorem live_alias_key {s : PublishSnapshot} {r : ConflictResolution} (hs : Storable s) {id : Uuid}
    (h : rowKey URL_ALIAS id ∈ unwritten s r) :
    rowKey URL_ALIAS id ∈ skipped_entities (detect_conflicts s) r := by
  simp only [unwritten, List.mem_append, mem_skipped_entities, List.mem_map] at h
  rw [mem_skipped_entities]
  rcases h with ⟨c, ((hc | hc) | hc), hk, hr⟩ | ⟨c, hc, hk⟩
  · exact ⟨c, hc, hk, hr⟩
  · obtain ⟨_, _, _, rfl⟩ := needed_conflict hc
    exact absurd (congrArg Prod.fst hk) ITEM_ne_URL_ALIAS
  · rcases plan_dependents_held hc with ⟨a, ha, rfl⟩ | ⟨_, _, _, rfl⟩
    · have : a.alias = uuidText id := congrArg Prod.snd hk
      exact absurd (this ▸ hs.slash a ha) (uuidText_head id)
    · exact absurd (congrArg Prod.fst hk).symm URL_ALIAS_ne_MENU_LINK
  · obtain ⟨_, _, _, rfl⟩ := needed_conflict hc
    exact absurd (congrArg Prod.fst hk) ITEM_ne_URL_ALIAS

theorem live_link_key {s : PublishSnapshot} {r : ConflictResolution} (hs : Storable s)
    {l : LiveMenuLink} (hl : l ∈ s.live.menu_links) (h : rowKey MENU_LINK l.id ∈ unwritten s r) :
    rowKey MENU_LINK l.id ∈ skipped_entities (detect_conflicts s) r := by
  simp only [unwritten, List.mem_append, mem_skipped_entities, List.mem_map] at h
  rw [mem_skipped_entities]
  rcases h with ⟨c, ((hc | hc) | hc), hk, hr⟩ | ⟨c, hc, hk⟩
  · exact ⟨c, hc, hk, hr⟩
  · obtain ⟨_, _, _, rfl⟩ := needed_conflict hc
    exact absurd (congrArg Prod.fst hk) ITEM_ne_MENU_LINK
  · rcases plan_dependents_held hc with ⟨_, _, rfl⟩ | ⟨m, hm, _, rfl⟩
    · exact absurd (congrArg Prod.fst hk) URL_ALIAS_ne_MENU_LINK
    · exact absurd (congrArg Prod.snd hk) (hs.linkOnce m hm l hl)
  · obtain ⟨_, _, _, rfl⟩ := needed_conflict hc
    exact absurd (congrArg Prod.fst hk) ITEM_ne_MENU_LINK

theorem detected_sub_unwritten {s : PublishSnapshot} {r : ConflictResolution} {k : Key}
    (h : k ∈ skipped_entities (detect_conflicts s) r) : k ∈ unwritten s r := by
  rw [mem_skipped_entities] at h
  obtain ⟨c, hc, h⟩ := h
  simp only [unwritten, List.mem_append, mem_skipped_entities]
  exact .inl ⟨c, .inl (.inl hc), h⟩

/-- An item whose deletion would take a skipped Live row is held. -/
theorem needed_is_unwritten {s : PublishSnapshot} {r : ConflictResolution} {x : Uuid}
    (hx : x ∈ item_deletions s)
    (h : needed_rows s (skipped_entities (detect_conflicts s) r) x ≠ []) :
    rowKey ITEM x ∈ unwritten s r := by
  simp only [unwritten, List.mem_append, List.mem_map]
  refine .inr ⟨⟨ITEM, uuidText x, .NeededBySkipped
    (needed_rows s (skipped_entities (detect_conflicts s) r) x)⟩, ?_, rfl⟩
  simp only [neededOf, needed_by_skipped, List.mem_filterMap, mem_sortIds]
  exact ⟨x, hx, by simp [h]⟩

/-- What the deletion of several items takes, the deletion of one of them
does, under fewer skips. -/
theorem cascade_alias_of_one {s : PublishSnapshot} {k k' : List Key} {deleted : List Uuid}
    {a : AliasRef} (hk : ∀ x ∈ k', x ∈ k) (h : a ∈ cascade_aliases s k deleted) :
    ∃ x ∈ deleted, a ∈ cascade_aliases s k' [x] := by
  rcases mem_cascade_aliases.mp h with ⟨b, hb, hp, he⟩ | ⟨b, hb, hp, hn, he⟩
  · obtain ⟨x, hx, hd⟩ := mem_pointsInto.mp hp
    exact ⟨x, hd, mem_cascade_aliases.mpr
      (.inl ⟨b, hb, mem_pointsInto.mpr ⟨x, hx, by simp⟩, he⟩)⟩
  · obtain ⟨x, hx, hd⟩ := mem_pointsInto.mp hp
    exact ⟨x, hd, mem_cascade_aliases.mpr
      (.inr ⟨b, hb, mem_pointsInto.mpr ⟨x, hx, by simp⟩, fun h => hn (hk _ h), he⟩)⟩

theorem skipped_live_alias_not_deleted {s : PublishSnapshot} {r : ConflictResolution}
    (hs : Storable s) {a : LiveAlias} (ha : a ∈ s.live.aliases)
    (hk : rowKey URL_ALIAS a.id ∈ unwritten s r) :
    a.id ∉ deleted_aliases s (unwritten s r) (deleted_items s (unwritten s r)) := by
  intro h
  rcases (mem_deleted_aliases.mp h).1 with ⟨b, hb, he⟩ | ⟨_, hn⟩
  · obtain ⟨x, hx, hb'⟩ := cascade_alias_of_one (fun _ => detected_sub_unwritten) hb
    obtain ⟨hxd, hxn⟩ := mem_deleted_items.mp hx
    refine hxn (needed_is_unwritten hxd ?_)
    have : a.id ∈ sortIds (((cascade_aliases s (skipped_entities (detect_conflicts s) r) [x]).map
        (·.id)).filter fun id => (s.live.aliases.any fun a => a.id == id)
          && (skipped_entities (detect_conflicts s) r).contains (rowKey URL_ALIAS id)) := by
      simp only [mem_sortIds, List.mem_filter, List.mem_map, Bool.and_eq_true, List.any_eq_true,
        beq_iff_eq, List.contains_iff_mem]
      exact ⟨⟨b, hb', he⟩, ⟨a, ha, rfl⟩, live_alias_key hs hk⟩
    unfold needed_rows
    simp only [ne_eq, List.append_eq_nil_iff, List.map_eq_nil_iff, not_and]
    intro h0; rw [h0] at this; cases this
  · exact hn hk

theorem skipped_live_link_not_deleted {s : PublishSnapshot} {r : ConflictResolution}
    (hs : Storable s) {l : LiveMenuLink} (hl : l ∈ s.live.menu_links)
    (hk : rowKey MENU_LINK l.id ∈ unwritten s r) :
    l.id ∉ deleted_links s (unwritten s r) (deleted_items s (unwritten s r)) := by
  intro h
  rcases (mem_deleted_links.mp h).1 with ⟨hc, _⟩ | ⟨_, hn⟩
  · rcases mem_cascade_links.mp hc with ⟨m, hm, ht, he⟩ | ⟨m, hm, _, _, he⟩
    · have : ∃ x ∈ deleted_items s (unwritten s r),
          link_taken (cascade_aliases s (skipped_entities (detect_conflicts s) r) [x]) [x]
            m.path m.tenant = true := by
        rcases link_taken_iff.mp ht with ⟨x, hx, hd⟩ | ⟨hn, a, ha, hp, ht⟩
        · exact ⟨x, hd, link_taken_iff.mpr (.inl ⟨x, hx, by simp⟩)⟩
        · obtain ⟨x, hd, ha'⟩ := cascade_alias_of_one (fun _ => detected_sub_unwritten) ha
          exact ⟨x, hd, link_taken_iff.mpr (.inr ⟨hn, a, ha', hp, ht⟩)⟩
      obtain ⟨x, hx, ht⟩ := this
      obtain ⟨hxd, hxn⟩ := mem_deleted_items.mp hx
      refine hxn (needed_is_unwritten hxd ?_)
      have : l.id ∈ sortIds ((cascade_links s (skipped_entities (detect_conflicts s) r) [x]).filter
          fun id => (s.live.menu_links.any fun l => l.id == id)
            && (skipped_entities (detect_conflicts s) r).contains (rowKey MENU_LINK id)) := by
        simp only [mem_sortIds, List.mem_filter, Bool.and_eq_true, List.any_eq_true, beq_iff_eq,
          List.contains_iff_mem]
        exact ⟨mem_cascade_links.mpr (.inl ⟨m, hm, ht, he⟩), ⟨l, hl, rfl⟩, live_link_key hs hl hk⟩
      unfold needed_rows
      simp only [ne_eq, List.append_eq_nil_iff, List.map_eq_nil_iff, not_and]
      intro _ h0; rw [h0] at this; cases this
    · exact absurd (congrArg uuidText he) (hs.linkOnce m hm l hl)
  · exact hn hk

theorem staged_alias_not_deleted {s : PublishSnapshot} {r : ConflictResolution} (hs : Storable s)
    {a : StagedAlias} (ha : a ∈ s.aliases)
    (h : (URL_ALIAS, a.alias) ∈ unwritten s r ∨ ∃ x, item_of_path a.source = some x
      ∧ rowKey ITEM x ∈ unwritten s r) :
    a.id ∉ deleted_aliases s (unwritten s r) (deleted_items s (unwritten s r)) := by
  intro hd
  rcases (mem_deleted_aliases.mp hd).1 with ⟨b, hb, he⟩ | ⟨hrec, _⟩
  · rcases mem_cascade_aliases.mp hb with ⟨b, hm, _, rfl⟩ | ⟨b, hm, hp, hn, rfl⟩
    · exact hs.aliasOnce a ha b hm he.symm
    · obtain rfl := hs.aliasIds b hm a ha he
      rcases h with h | ⟨x, hx, h⟩
      · exact hn h
      · obtain ⟨y, hy, hd⟩ := mem_pointsInto.mp hp
        rw [hx] at hy; cases hy
        exact (mem_deleted_items.mp hd).2 h
  · exact hs.aliasRecord a ha hrec

theorem item_fate_of_skipped {s : PublishSnapshot} {k : List Key} {items : ItemsPlan}
    {path : String} {x : Uuid} (hx : item_of_path path = some x) (h : rowKey ITEM x ∈ k) :
    item_fate s k items path = some .Skipped := by
  unfold item_fate; rw [hx]; dsimp only; rw [ite_eq_left (mem_item_skipped.mpr h)]

theorem alias_fate_of_skipped {s : PublishSnapshot} {k : List Key} {items : ItemsPlan}
    {a : StagedAlias} (h : (URL_ALIAS, a.alias) ∈ k ∨ ∃ x, item_of_path a.source = some x
      ∧ rowKey ITEM x ∈ k) : alias_fate s k items a = some .Skipped := by
  unfold alias_fate
  split
  · rfl
  · rename_i hn
    rcases h with h | ⟨x, hx, h⟩
    · exact absurd (List.contains_iff_mem.mpr h) hn
    · exact item_fate_of_skipped hx h

theorem unmoved_of_left {s : PublishSnapshot} {k : List Key} {items : ItemsPlan} {gone : List Uuid}
    {a : StagedAlias} (ha : a ∈ s.aliases) (hg : a.id ∉ gone)
    (hf : alias_fate s k items a = some .Skipped) :
    unmoved_alias s k items gone a.alias ≠ none := by
  have : (((left_aliases s gone).filter fun b => b.alias == a.alias).map
      (alias_fate s k items)).contains (some .Skipped) = true := by
    rw [List.contains_iff_mem, List.mem_map]
    refine ⟨a, ?_, hf⟩
    simp only [left_aliases, List.mem_filter, Bool.not_eq_true', ← Bool.not_eq_true,
      List.contains_iff_mem, beq_self_eq_true, and_true]
    exact ⟨ha, hg⟩
  unfold unmoved_alias
  simp only
  split
  · simp
  · simp

/-- No step writes a skipped entity, nor an alias or menu link that leads to one: a skipped item keeps its aliases and its menu links, and a skipped alias keeps the menu links through it. -/
theorem skip_writes_nothing (s : PublishSnapshot) (r : ConflictResolution) (hs : Storable s)
    (e : Entity) (h : LeftAlone s r e) :
    ∀ st ∈ (plan_publish s r).steps, st.entity ≠ some e := by
  intro st hst he
  have named : ∀ {path}, NamesSkipped s r path →
      ∃ x, item_of_path path = some x ∧ rowKey ITEM x ∈ unwritten s r :=
    fun ⟨x, hx, h⟩ => ⟨x, hx, mem_unwritten.mpr h⟩
  have kept : ∀ {path}, NamesKept s r path → ∃ x, item_of_path path = some x
      ∧ x ∈ kept_items s (deleted_items s (unwritten s r)) :=
    fun ⟨x, hx, hd, h⟩ => ⟨x, hx, mem_kept_items.mpr
      ⟨hd, fun hm => (mem_deleted_items.mp hm).2 (mem_unwritten.mpr h)⟩⟩
  cases h with
  | item x h =>
    have h := mem_unwritten.mpr h
    cases st <;> cases he
    · exact (mem_moved_items.mp (moveItem_mem hst)).2 h
    · exact (mem_deleted_items.mp (deleteItem_mem hst)).2 h
    · obtain ⟨p, hp, hi, _⟩ := revision_mem hst
      exact (mem_published_revisions.mp hp).2.1 (hi ▸ h)
  | stagedAlias a ha h =>
    have h : (URL_ALIAS, a.alias) ∈ unwritten s r ∨ ∃ x, item_of_path a.source = some x
        ∧ rowKey ITEM x ∈ unwritten s r := h.imp mem_unwritten.mpr named
    cases st <;> cases he
    rotate_left
    · obtain ⟨b, hb, hi, _, hf⟩ := mem_movedAliases.mp (moveAlias_mem hst)
      obtain rfl := hs.aliasIds b hb a ha hi
      rw [alias_fate_of_skipped h] at hf; cases hf
    · exact staged_alias_not_deleted hs ha h (deleteAlias_mem hst)
  | liveAlias a ha h =>
    cases st <;> cases he
    rotate_left
    · obtain ⟨b, hb, hi, _⟩ := mem_movedAliases.mp (moveAlias_mem hst)
      exact hs.aliasOnce b hb a ha hi
    · rcases h with h | h
      · exact skipped_live_alias_not_deleted hs ha (mem_unwritten.mpr h) (deleteAlias_mem hst)
      · exact (mem_deleted_aliases.mp (deleteAlias_mem hst)).2 a ha
          (mem_pointsInto.mpr (kept h)) rfl
  | stagedLink l hl h =>
    cases st <;> cases he
    rotate_left
    · obtain ⟨m, hm, hi, _, hf⟩ := mem_movedLinks (moveMenuLink_mem hst)
      obtain rfl := hs.linkIds m hm l hl hi
      unfold menu_link_fate at hf
      split at hf
      · cases hf
      · rename_i hn
        rcases h with h | h
        · exact hn (List.contains_iff_mem.mpr (mem_unwritten.mpr h))
        · obtain ⟨x, hx, h⟩ := named h
          rw [ite_eq_right (by simp [through_alias, hx]), item_fate_of_skipped hx h] at hf
          cases hf
    · rcases (mem_deleted_links.mp (deleteMenuLink_mem hst)).1 with ⟨hc, _⟩ | ⟨hrec, _⟩
      · rcases mem_cascade_links.mp hc with ⟨m, hm, _, hi⟩ | ⟨m, hm, hn, ht, hi⟩
        · exact hs.linkOnce l hl m hm (congrArg uuidText hi.symm)
        · obtain rfl := hs.linkIds m hm l hl hi
          rcases h with h | h
          · exact hn (mem_unwritten.mpr h)
          · obtain ⟨x, hx, h⟩ := named h
            rcases link_taken_iff.mp ht with ⟨y, hy, hd⟩ | ⟨hy, _⟩ <;> rw [hx] at hy <;> cases hy
            exact (mem_deleted_items.mp hd).2 h
      · exact hs.linkRecord l hl hrec
  | stagedLinkThrough l a hl ha hp ht hn h =>
    have h : (URL_ALIAS, a.alias) ∈ unwritten s r ∨ ∃ x, item_of_path a.source = some x
        ∧ rowKey ITEM x ∈ unwritten s r := h.imp mem_unwritten.mpr named
    cases st <;> cases he
    rotate_left
    · obtain ⟨m, hm, hi, _, hf⟩ := mem_movedLinks (moveMenuLink_mem hst)
      obtain rfl := hs.linkIds m hm l hl hi
      unfold menu_link_fate at hf
      split at hf
      · cases hf
      · rw [ite_eq_left (by simp [through_alias, hn]), ← hp] at hf
        exact unmoved_of_left ha (staged_alias_not_deleted hs ha h) (alias_fate_of_skipped h) hf
    · rcases (mem_deleted_links.mp (deleteMenuLink_mem hst)).1 with ⟨_, hc⟩ | ⟨hrec, _⟩
      · refine hc ?_
        have hstay : staged_alias_stays (unwritten s r) a = true := by
          unfold staged_alias_stays
          rw [Bool.or_eq_true]
          rcases h with h | ⟨x, hx, h⟩
          · exact .inl (List.contains_iff_mem.mpr h)
          · right; rw [hx]; exact mem_item_skipped.mpr h
        simp only [links_of_aliases_that_stay, List.mem_append, List.mem_map, List.mem_filter,
          Bool.or_eq_true, Bool.and_eq_true, List.any_eq_true, beq_iff_eq, through_alias,
          Option.isNone_iff_eq_none]
        exact .inr ⟨l, ⟨hl, .inr ⟨hn, a, ha, ⟨hstay, hp⟩, ht⟩⟩, rfl⟩
      · exact hs.linkRecord l hl hrec
  | liveLink l hl h =>
    cases st <;> cases he
    rotate_left
    · obtain ⟨m, hm, hi, _⟩ := mem_movedLinks (moveMenuLink_mem hst)
      exact hs.linkOnce m hm l hl (congrArg uuidText hi)
    · rcases h with h | h
      · exact skipped_live_link_not_deleted hs hl (mem_unwritten.mpr h) (deleteMenuLink_mem hst)
      · exact (mem_deleted_links.mp (deleteMenuLink_mem hst)).2
          (mem_kept_links.mpr ⟨l, hl, rfl, .inl (kept h)⟩)
  | liveLinkThrough l a hl ha hp ht hn h =>
    cases st <;> cases he
    rotate_left
    · obtain ⟨m, hm, hi, _⟩ := mem_movedLinks (moveMenuLink_mem hst)
      exact hs.linkOnce m hm l hl (congrArg uuidText hi)
    · exact (mem_deleted_links.mp (deleteMenuLink_mem hst)).2
        (mem_kept_links.mpr ⟨l, hl, rfl, .inr ⟨hn, a, ha, mem_pointsInto.mpr (kept h), hp, ht⟩⟩)

/-- A menu link that leads through a Live alias whose recorded deletion is skipped goes only if the stage deletes the link itself, even when the alias's path is also that of a page the publish deletes. -/
theorem a_skipped_alias_deletion_keeps_its_links (s : PublishSnapshot) (r : ConflictResolution)
    (row : LiveRow) (hrow : row ∈ s.live.rows)
    (hkind : row.entity_type = URL_ALIAS) (hskip : Skipped s r (rowKey URL_ALIAS row.id))
    (id : Uuid) (path : String) (tenant : Option Uuid)
    (hl : (∃ l ∈ s.live.menu_links, l.id = id ∧ l.path = path ∧ l.tenant = tenant)
      ∨ ∃ l ∈ s.menu_links, l.id = id ∧ l.path = path ∧ l.tenant = tenant)
    (hp : row.label = path) (hn : item_of_path path = none)
    (ht : same_site row.tenant tenant = true)
    (h : .DeleteMenuLink id ∈ (plan_publish s r).steps) : linkRecorded s id := by
  rcases (mem_deleted_links.mp (deleteMenuLink_mem h)).1 with ⟨_, hc⟩ | ⟨hrec, _⟩
  · refine absurd ?_ hc
    have ht' : through_kept_live_alias s (unwritten s r) path tenant = true := by
      simp only [through_kept_live_alias, through_alias, hn, Option.isNone_none, Bool.true_and,
        List.any_eq_true, Bool.and_eq_true, beq_iff_eq, List.contains_iff_mem]
      exact ⟨row, hrow, ⟨⟨hkind, mem_unwritten.mpr hskip⟩, hp⟩, ht⟩
    simp only [links_of_aliases_that_stay, List.mem_append, List.mem_map, List.mem_filter,
      Bool.or_eq_true]
    rcases hl with ⟨l, hl, rfl, rfl, rfl⟩ | ⟨l, hl, rfl, rfl, rfl⟩
    · exact .inl ⟨l, ⟨hl, ht'⟩, rfl⟩
    · exact .inr ⟨l, ⟨hl, .inl ht'⟩, rfl⟩
  · exact hrec

theorem staged_link_of {s : PublishSnapshot}
    (ids : ∀ l ∈ s.menu_links, ∀ m ∈ s.menu_links, l.id = m.id → l = m)
    {l : StagedMenuLink} (hl : l ∈ s.menu_links) : staged_link s l.id = some l := by
  cases h : staged_link s l.id with
  | none =>
    have := lastWhere_isSome (p := fun m : StagedMenuLink => m.id == l.id) hl (by simp)
    unfold staged_link at h; rw [h] at this; obtain ⟨_, h⟩ := this; cases h
  | some m =>
    have hm := lastWhere_some h
    rw [ids m hm.1 l hl (by simpa using hm.2)]

theorem staged_link_some {s : PublishSnapshot} {id : Uuid} {l : StagedMenuLink}
    (h : staged_link s id = some l) : l ∈ s.menu_links ∧ l.id = id := by
  have hm := lastWhere_some h; exact ⟨hm.1, by simpa using hm.2⟩

/-- A menu link whose parent the stage holds moves only when the parent moves or goes: nothing is published under a link that stays, skipped or held. -/
theorem nothing_moves_under_a_link_that_stays (s : PublishSnapshot) (r : ConflictResolution)
    (hs : Storable s) (l p : StagedMenuLink) (hl : l ∈ s.menu_links) (hp : p ∈ s.menu_links)
    (hlp : l.parent = some p.id)
    (hmove : .MoveMenuLink p.id ∉ (plan_publish s r).steps)
    (hgone : .DeleteMenuLink p.id ∉ (plan_publish s r).steps) :
    .MoveMenuLink l.id ∉ (plan_publish s r).steps := by
  intro h
  have he : (plan_publish s r).steps = (itemsOf s r).steps ++ (dependentsOf s r).steps := by
    rcases steps_eq s r with ⟨_, _, he⟩ | he
    · rw [he] at h; cases h
    · exact he
  have dep : ∀ st ∈ (dependentsOf s r).steps, st ∈ (plan_publish s r).steps := fun st h => by
    rw [he]; exact List.mem_append_right _ h
  have hin := moveMenuLink_mem h
  obtain ⟨pre, post, hsplit⟩ := List.append_of_mem hin
  have hc := movedLinks_order hsplit
  have hng : p.id ∉ deleted_links s (unwritten s r) (itemsOf s r).deleted := fun hg =>
    hgone (dep _ (by
      rw [dependentsOf, dependents_steps_eq]
      simp only [List.mem_append, List.mem_map]
      exact .inr (.inl ⟨_, hg, rfl⟩)))
  have hab : above s (deleted_links s (unwritten s r) (itemsOf s r).deleted) l = .Staged p.id := by
    unfold above; rw [hlp]; unfold climb; rw [staged_link_of hs.linkIds hp]; dsimp only
    rw [ite_eq_right (by simpa [List.contains_iff_mem] using hng)]
  unfold can_move at hc
  rw [staged_link_of hs.linkIds hl] at hc
  simp only [hab, List.contains_iff_mem] at hc
  refine hmove (dep _ ?_)
  rw [dependentsOf, dependents_steps_eq]
  simp only [List.mem_append, List.mem_map]
  exact .inr (.inr (.inr (.inl ⟨_, by rw [hsplit]; simp [hc], rfl⟩)))

end Trovato.StagePublish
