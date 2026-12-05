import Trovato.Access

/-!
# What the item access rule guarantees

Theorems about `Trovato.Access.decide_item_access`, the model of the Rust
`decide_item_access`. Each is proven by the Lean kernel from the
definitions in `Trovato/Access.lean`; the differential test checks that the
Rust function gives the same answer as the model, so these hold of the code
that ships. `verification/README.md` says each in plain words.

The file has two parts: lemmas about each step, then the theorems.
-/

namespace Trovato.Access
open AccessDecision

/-! ## Lemmas: what each step can answer -/

theorem decide_eq (f : AccessFacts) : decide_item_access f =
    match step_bypass f with
    | some d => d
    | none => match step_stage f with
      | some d => d
      | none => match step_groups f with
        | some d => d
        | none => match step_published f with
          | some d => d
          | none => match step_plugins f with
            | some d => d
            | none => step_roles f := by
  unfold decide_item_access
  cases step_bypass f <;> cases step_stage f <;> cases step_groups f <;>
    cases step_published f <;> cases step_plugins f <;> rfl

theorem step_bypass_some {f d} (h : step_bypass f = some d) :
    d = allow .Bypass ∧ (f.viewer.admin = true ∨ f.viewer.background = true) := by
  unfold step_bypass at h; split at h <;> simp_all

theorem step_bypass_none {f} : step_bypass f = none ↔ f.viewer.admin = false ∧ f.viewer.background = false := by
  unfold step_bypass; split <;> rename_i h <;> cases ha : f.viewer.admin <;> cases hb : f.viewer.background <;> simp_all

theorem step_stage_some {f d} (h : step_stage f = some d) :
    d = deny .StageMissing ∨ d = deny .InternalStageAnonymous := by
  unfold step_stage at h; split at h
  · simp_all
  · split at h <;> simp_all

theorem step_stage_none {f} (h : step_stage f = none) :
    f.stage ≠ .Missing ∧ ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false) := by
  unfold step_stage at h; split at h
  · simp_all
  · rename_i heq; split at h
    · simp_all
    · rw [heq]; simp_all [stage_is_internal]; cases ‹StageVisibilityFact› <;> simp_all

theorem step_groups_some {f d} (h : step_groups f = some d) :
    (d = deny .GroupUnreadable) ∨ (d = allow .GroupAllow ∧ group_decision f = .Allow)
    ∨ (d = deny .GroupDeny ∧ group_decision f = .Deny) := by
  unfold step_groups at h; split at h
  · simp_all
  · split at h <;> simp_all

theorem step_groups_none {f} (h : step_groups f = none) : group_decision f = .Ungoverned := by
  unfold step_groups at h; split at h
  · simp_all
  · split at h <;> simp_all

theorem step_published_some {f d} (h : step_published f = some d) :
    d = allow .PublishedFastPath ∧ f.operation = "view" ∧ stage_is_internal f.stage = false
    ∧ f.item.published = true ∧ has_permission f.viewer ACCESS_CONTENT = true := by
  unfold step_published at h; split at h <;> simp_all

theorem step_plugins_some {f d} (h : step_plugins f = some d) :
    (d = deny .PluginDeny ∧ .Deny ∈ f.plugins)
    ∨ (d = allow .PluginGrant ∧ .Grant ∈ f.plugins ∧ .Deny ∉ f.plugins ∧ plugin_grant_counts f = true) := by
  unfold step_plugins at h; split at h
  · simp_all
  · split at h <;> simp_all

theorem step_plugins_none {f} (h : step_plugins f = none) :
    .Deny ∉ f.plugins ∧ ¬(.Grant ∈ f.plugins ∧ plugin_grant_counts f = true) := by
  unfold step_plugins at h; split at h
  · simp_all
  · split at h <;> simp_all

/-- A role permission for any author's items is held (step 6's first test). -/
def any_grant (f : AccessFacts) : Bool :=
  (ROLE_GRANTS.filter (!·.own)).any fun g =>
    has_permission f.viewer (g.permission f.operation f.item.item_type)

/-- A role permission for the viewer's own items is held (step 6's second test). -/
def own_grant (f : AccessFacts) : Bool :=
  (ROLE_GRANTS.filter (·.own)).any fun g =>
    has_permission f.viewer (g.permission f.operation f.item.item_type)

/-- The viewer is the signed in author. -/
def is_author (f : AccessFacts) : Prop :=
  f.viewer.authenticated = true ∧ f.viewer.id = f.item.author_id

theorem step_roles_cases (f : AccessFacts) :
    (step_roles f = allow .RoleAny ∧ any_grant f = true)
    ∨ (step_roles f = allow .RoleOwn ∧ any_grant f = false ∧ is_author f ∧ own_grant f = true)
    ∨ (step_roles f = allow .RoleOwnUnpublished ∧ any_grant f = false ∧ is_author f
        ∧ own_grant f = false ∧ f.operation = "view" ∧ f.item.published = false
        ∧ has_permission f.viewer VIEW_OWN_UNPUBLISHED = true)
    ∨ (step_roles f = deny .NoGrant ∧ any_grant f = false
        ∧ (is_author f → own_grant f = false ∧
            ¬(f.operation = "view" ∧ f.item.published = false
              ∧ has_permission f.viewer VIEW_OWN_UNPUBLISHED = true))) := by
  have e : step_roles f =
      if any_grant f then allow .RoleAny
      else if f.viewer.authenticated && f.viewer.id == f.item.author_id then
        if own_grant f then allow .RoleOwn
        else if f.operation == "view" && f.viewer.authenticated && !f.item.published
            && has_permission f.viewer VIEW_OWN_UNPUBLISHED
        then allow .RoleOwnUnpublished
        else deny .NoGrant
      else deny .NoGrant := rfl
  rw [e]; unfold is_author
  cases any_grant f <;> cases own_grant f <;> cases f.viewer.authenticated <;>
    cases f.item.published <;> cases has_permission f.viewer VIEW_OWN_UNPUBLISHED <;>
    by_cases h1 : f.viewer.id = f.item.author_id <;> by_cases h2 : f.operation = "view" <;>
    simp [h1, h2, allow, deny]

/-- The six ways the rule can end. -/
theorem decide_cases (f : AccessFacts) :
    step_bypass f = some (decide_item_access f)
    ∨ (step_bypass f = none ∧ step_stage f = some (decide_item_access f))
    ∨ (step_bypass f = none ∧ step_stage f = none ∧ step_groups f = some (decide_item_access f))
    ∨ (step_bypass f = none ∧ step_stage f = none ∧ step_groups f = none
        ∧ step_published f = some (decide_item_access f))
    ∨ (step_bypass f = none ∧ step_stage f = none ∧ step_groups f = none
        ∧ step_published f = none ∧ step_plugins f = some (decide_item_access f))
    ∨ (step_bypass f = none ∧ step_stage f = none ∧ step_groups f = none
        ∧ step_published f = none ∧ step_plugins f = none ∧ decide_item_access f = step_roles f) := by
  rw [decide_eq]
  cases step_bypass f <;> cases step_stage f <;> cases step_groups f <;>
    cases step_published f <;> cases step_plugins f <;> simp

/-- The steps that allow. -/
def allowing : AccessStep → Bool
  | .Bypass | .GroupAllow | .PublishedFastPath | .PluginGrant
  | .RoleAny | .RoleOwn | .RoleOwnUnpublished => true
  | _ => false

theorem allowed_iff_step (f : AccessFacts) :
    (decide_item_access f).allowed = allowing (decide_item_access f).step := by
  rcases decide_cases f with h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
  · obtain ⟨h, _⟩ := step_bypass_some h; rw [h]; rfl
  · rcases step_stage_some h with h | h <;> rw [h] <;> rfl
  · rcases step_groups_some h with h | ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> rfl
  · obtain ⟨h, _⟩ := step_published_some h; rw [h]; rfl
  · rcases step_plugins_some h with ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> rfl
  · rw [h]; rcases step_roles_cases f with ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> rfl


theorem step_groups_none_iff {f} : step_groups f = none ↔ group_decision f = .Ungoverned := by
  refine ⟨step_groups_none, fun h => ?_⟩
  unfold step_groups
  cases hg : f.groups
  · cases hb : bypasses_groups f.viewer
    · simp [group_decision, hb, hg] at h
    · simp [GroupAccessFacts.is_unreadable, h]
  · simp [GroupAccessFacts.is_unreadable, h]

theorem any_grant_view {f : AccessFacts} (h : f.operation = "view") :
    any_grant f = true ↔
      (has_permission f.viewer "view any content" = true
        ∨ has_permission f.viewer ("view any " ++ f.item.item_type) = true
        ∨ has_permission f.viewer ("view " ++ f.item.item_type ++ " content") = true) := by
  simp [any_grant, ROLE_GRANTS, RoleGrant.permission, h]

theorem own_grant_view {f : AccessFacts} (h : f.operation = "view") :
    own_grant f = true ↔
      (has_permission f.viewer "view own content" = true
        ∨ has_permission f.viewer ("view own " ++ f.item.item_type) = true) := by
  simp [own_grant, ROLE_GRANTS, RoleGrant.permission, h]

theorem allowed_of_step {f : AccessFacts} {s : AccessStep} (h : (decide_item_access f).step = s)
    (hs : allowing s = true) : (decide_item_access f).allowed = true := by
  rw [allowed_iff_step, h, hs]

/-- The anonymous visitor: not signed in, not the administrator, not the
background principal. -/
def anonymous (v : ViewerFacts) : Prop :=
  v.authenticated = false ∧ v.admin = false ∧ v.background = false

/-! ## Theorem 1: default deny -/

/-- Default deny: when no step's grant condition holds, the answer is deny. -/
theorem default_deny (f : AccessFacts)
    (no_bypass : f.viewer.admin = false ∧ f.viewer.background = false)
    (no_group_allow : group_decision f ≠ .Allow)
    (no_fast_path : ¬(f.operation = "view" ∧ stage_is_internal f.stage = false
      ∧ f.item.published = true ∧ has_permission f.viewer ACCESS_CONTENT = true))
    (no_plugin_grant : ¬(.Grant ∈ f.plugins ∧ .Deny ∉ f.plugins ∧ plugin_grant_counts f = true))
    (no_role_any : any_grant f = false)
    (no_role_own : is_author f → own_grant f = false ∧
      ¬(f.operation = "view" ∧ f.item.published = false
        ∧ has_permission f.viewer VIEW_OWN_UNPUBLISHED = true)) :
    (decide_item_access f).allowed = false := by
  rw [allowed_iff_step]
  rcases decide_cases f with h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
  · have := (step_bypass_some h).2; simp_all
  · rcases step_stage_some h with h | h <;> rw [h] <;> rfl
  · rcases step_groups_some h with h | ⟨h, hg⟩ | ⟨h, _⟩
    · rw [h]; rfl
    · exact absurd hg no_group_allow
    · rw [h]; rfl
  · have := step_published_some h; exact absurd this.2 no_fast_path
  · rcases step_plugins_some h with ⟨h, _⟩ | ⟨_, hg⟩
    · rw [h]; rfl
    · exact absurd hg no_plugin_grant
  · rw [h]; rcases step_roles_cases f with ⟨_, h⟩ | ⟨_, h, _⟩ | ⟨_, h, _⟩ | ⟨h, _⟩
    · simp_all
    · simp_all
    · simp_all
    · rw [h]; rfl

/-! ## Theorem 2: Internal stages -/

/-- The anonymous visitor is denied every operation on an item on an Internal stage. -/
theorem anonymous_never_on_internal_stage (f : AccessFacts) (anon : anonymous f.viewer)
    (internal : stage_is_internal f.stage = true) :
    decide_item_access f = deny .InternalStageAnonymous := by
  obtain ⟨hauth, hadmin, hbg⟩ := anon
  have hb : step_bypass f = none := step_bypass_none.mpr ⟨hadmin, hbg⟩
  have hs : step_stage f = some (deny .InternalStageAnonymous) := by
    unfold step_stage
    cases hst : f.stage with
    | Missing => simp [hst, stage_is_internal] at internal
    | Found _ v => cases v <;> simp_all [stage_is_internal]
  rw [decide_eq, hb, hs]

/-! ## Theorem 3: unpublished items -/

/-- Viewing an unpublished item: the fast path never decides it, and it is allowed exactly when one of six steps decides it with its condition holding. -/
theorem unpublished_view (f : AccessFacts) (view : f.operation = "view")
    (unpublished : f.item.published = false) :
    (decide_item_access f).step ≠ .PublishedFastPath ∧
    ((decide_item_access f).allowed = true ↔
      ((decide_item_access f).step = .Bypass
        ∧ (f.viewer.admin = true ∨ f.viewer.background = true))
      ∨ ((decide_item_access f).step = .GroupAllow
        ∧ group_decision f = .Allow
        ∧ ¬(f.viewer.authenticated = false ∧ stage_is_internal f.stage = true))
      ∨ ((decide_item_access f).step = .PluginGrant
        ∧ .Grant ∈ f.plugins ∧ .Deny ∉ f.plugins ∧ group_decision f = .Ungoverned)
      ∨ ((decide_item_access f).step = .RoleAny
        ∧ (has_permission f.viewer "view any content" = true
          ∨ has_permission f.viewer ("view any " ++ f.item.item_type) = true
          ∨ has_permission f.viewer ("view " ++ f.item.item_type ++ " content") = true))
      ∨ ((decide_item_access f).step = .RoleOwn
        ∧ f.viewer.authenticated = true ∧ f.viewer.id = f.item.author_id
        ∧ (has_permission f.viewer "view own content" = true
          ∨ has_permission f.viewer ("view own " ++ f.item.item_type) = true))
      ∨ ((decide_item_access f).step = .RoleOwnUnpublished
        ∧ f.viewer.authenticated = true ∧ f.viewer.id = f.item.author_id
        ∧ has_permission f.viewer VIEW_OWN_UNPUBLISHED = true)) := by
  have cases' := decide_cases f
  constructor
  · rcases cases' with h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
    · rw [(step_bypass_some h).1]; decide
    · rcases step_stage_some h with h | h <;> rw [h] <;> decide
    · rcases step_groups_some h with h | ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> decide
    · have := (step_published_some h).2.2.2.1; simp_all
    · rcases step_plugins_some h with ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> decide
    · rw [h]; rcases step_roles_cases f with ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> decide
  constructor
  · intro hallowed
    rcases cases' with h | ⟨_, h⟩ | ⟨_, hs, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, hg, _, h⟩ | ⟨_, _, _, _, _, h⟩
    · obtain ⟨hd, hc⟩ := step_bypass_some h; left; rw [hd]; exact ⟨rfl, hc⟩
    · rcases step_stage_some h with hd | hd <;> rw [hd] at hallowed <;> simp [deny] at hallowed
    · rcases step_groups_some h with hd | ⟨hd, hc⟩ | ⟨hd, _⟩
      · rw [hd] at hallowed; simp [deny] at hallowed
      · right; left; rw [hd]
        exact ⟨rfl, hc, fun ⟨a, i⟩ => (step_stage_none hs).2 ⟨i, a⟩⟩
      · rw [hd] at hallowed; simp [deny] at hallowed
    · have := (step_published_some h).2.2.2.1; simp_all
    · rcases step_plugins_some h with ⟨hd, _⟩ | ⟨hd, hgr, hdn, _⟩
      · rw [hd] at hallowed; simp [deny] at hallowed
      · right; right; left; rw [hd]; exact ⟨rfl, hgr, hdn, step_groups_none hg⟩
    · rw [h] at hallowed ⊢
      rcases step_roles_cases f with ⟨hr, ha⟩ | ⟨hr, _, ⟨hau, hid⟩, ho⟩ | ⟨hr, _, ⟨hau, hid⟩, _, _, _, hv⟩ | ⟨hr, _⟩
      · right; right; right; left; rw [hr]; exact ⟨rfl, (any_grant_view view).mp ha⟩
      · right; right; right; right; left; rw [hr]; exact ⟨rfl, hau, hid, (own_grant_view view).mp ho⟩
      · right; right; right; right; right; rw [hr]; exact ⟨rfl, hau, hid, hv⟩
      · rw [hr] at hallowed; simp [deny] at hallowed
  · rintro (⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩) <;> exact allowed_of_step h rfl

/-- An anonymous visitor with no plugin Grant, no group allow and no `view any` permission never sees an unpublished item. -/
theorem anonymous_never_sees_unpublished (f : AccessFacts) (view : f.operation = "view")
    (unpublished : f.item.published = false) (anon : anonymous f.viewer)
    (no_plugin_grant : .Grant ∉ f.plugins) (no_group_allow : group_decision f ≠ .Allow)
    (no_view_any : has_permission f.viewer "view any content" = false
      ∧ has_permission f.viewer ("view any " ++ f.item.item_type) = false
      ∧ has_permission f.viewer ("view " ++ f.item.item_type ++ " content") = false) :
    (decide_item_access f).allowed = false := by
  obtain ⟨hauth, hadmin, hbg⟩ := anon
  cases hd : (decide_item_access f).allowed
  · rfl
  · rcases ((unpublished_view f view unpublished).2.mp hd) with
      ⟨_, h⟩ | ⟨_, h, _⟩ | ⟨_, h, _⟩ | ⟨_, h⟩ | ⟨_, h, _⟩ | ⟨_, h, _⟩ <;> simp_all

theorem step_stage_none_of {f : AccessFacts} (found : f.stage ≠ .Missing)
    (h : ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false)) :
    step_stage f = none := by
  unfold step_stage
  cases hs : f.stage with
  | Missing => exact absurd hs found
  | Found _ v => cases v <;> simp_all [stage_is_internal]

theorem step_published_none_of {f : AccessFacts}
    (h : ¬(f.operation = "view" ∧ stage_is_internal f.stage = false ∧ f.item.published = true
      ∧ has_permission f.viewer ACCESS_CONTENT = true)) :
    step_published f = none := by
  unfold step_published; split
  · rename_i hc; simp only [Bool.and_eq_true, beq_iff_eq, Bool.not_eq_true'] at hc
    exact absurd ⟨hc.1.1.1, hc.1.1.2, hc.1.2, hc.2⟩ h
  · rfl

/-! ## Theorem 4: a plugin's Deny -/

/-- A plugin's Deny beats every role grant: the answer is that Deny unless the bypass, the stage step, group rules on a governed item or the published fast path decided first, and on an item none of those decide, it is that Deny. -/
theorem plugin_deny_wins (f : AccessFacts) (deny_in : .Deny ∈ f.plugins) :
    (decide_item_access f = deny .PluginDeny
      ∨ (decide_item_access f).step = .Bypass
      ∨ step_stage f = some (decide_item_access f)
      ∨ (group_decision f ≠ .Ungoverned ∧ step_groups f = some (decide_item_access f))
      ∨ (decide_item_access f).step = .PublishedFastPath)
    ∧ (f.viewer.admin = false → f.viewer.background = false
      → f.stage ≠ .Missing
      → ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false)
      → group_decision f = .Ungoverned
      → ¬(f.operation = "view" ∧ stage_is_internal f.stage = false ∧ f.item.published = true
          ∧ has_permission f.viewer ACCESS_CONTENT = true)
      → decide_item_access f = deny .PluginDeny) := by
  have hp : step_plugins f = some (deny .PluginDeny) := by
    simp [step_plugins, deny_in]
  constructor
  · rcases decide_cases f with h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, hn, _⟩
    · right; left; rw [(step_bypass_some h).1]; rfl
    · right; right; left; exact h
    · right; right; right; left
      refine ⟨fun hu => ?_, h⟩
      rw [step_groups_none_iff.mpr hu] at h; cases h
    · right; right; right; right; rw [(step_published_some h).1]; rfl
    · left; rw [hp] at h; exact (Option.some.inj h).symm
    · rw [hp] at hn; cases hn
  · intro ha hb found hint hg hpub
    rw [decide_eq, step_bypass_none.mpr ⟨ha, hb⟩, step_stage_none_of found hint,
      step_groups_none_iff.mpr hg, step_published_none_of hpub, hp]

/-! ## Theorem 5: private groups -/

theorem group_decision_of_bypass {f : AccessFacts} (h : bypasses_groups f.viewer = true) :
    group_decision f = .Ungoverned := by
  simp [group_decision, h]

theorem group_decision_no_groups (f : AccessFacts) :
    group_decision { f with groups := .none } = .Ungoverned := by
  unfold group_decision
  cases bypasses_groups f.viewer <;> simp only [GroupAccessFacts.none, ite_true] <;>
    cases normalize_operation f.operation <;> simp

/-- Two facts that differ only in groups, where neither's groups decide,
get the same answer. -/
theorem decide_without_groups {f : AccessFacts} (g : GroupAccessFacts)
    (h : step_groups f = none) (h' : step_groups { f with groups := g } = none) :
    decide_item_access f = decide_item_access { f with groups := g } := by
  rw [decide_eq, decide_eq, h, h']; rfl

theorem filter_isEmpty {α} (l : List α) (p : α → Bool) : (l.filter p).isEmpty = !l.any p := by
  cases h : l.any p <;> simp_all [List.isEmpty_iff, List.filter_eq_nil_iff]

/-- Private groups: a view of grouped content by a viewer who does not skip group rules is allowed only by group rules, through a group where the viewer is an active member or whose type is not private; a type that does not govern view hides nothing, and a viewer who skips group rules is not affected by groups at all. -/
theorem private_groups (f : AccessFacts) (view : f.operation = "view")
    (own_standing : Standing) (listed : Bool) (gs : List GroupStanding)
    (content : f.groups = .Read none own_standing listed gs) :
    -- The rule.
    ((f.viewer.admin = false → f.viewer.background = false
        → has_permission f.viewer BYPASS_GROUP_ACCESS = false
        → listed = true → (∃ g ∈ gs, governs g.group_type "view" = true)
        → ((decide_item_access f).allowed = true → (decide_item_access f).step = .GroupAllow)
          ∧ ∀ g ∈ gs, governs g.group_type "view" = true
            → allowed_by f g.group_type g.standing (content_clauses "view") = true
            → g.standing.membership = .Active ∨ g.group_type.«private» = false)
    -- Limit 1: a type that does not govern `view` hides nothing.
    ∧ ((∀ g ∈ gs, governs g.group_type "view" = false)
        → decide_item_access f = decide_item_access { f with groups := .none })
    -- Limit 2: the administrator, the background principal and
    -- `bypass group access` skip group rules.
    ∧ ((f.viewer.admin = true ∨ f.viewer.background = true
          ∨ has_permission f.viewer BYPASS_GROUP_ACCESS = true)
        → decide_item_access f = decide_item_access { f with groups := .none })) := by
  have none_none : step_groups { f with groups := .none } = none :=
    step_groups_none_iff.mpr (group_decision_no_groups f)
  refine ⟨?_, ?_, ?_⟩
  · intro ha hb hbp hl ⟨g0, hg0, hgov0⟩
    have hbyp : bypasses_groups f.viewer = false := by simp [bypasses_groups, ha, hb, hbp]
    have governed : group_decision f ≠ .Ungoverned := by
      have hne : (gs.filter fun g => governs g.group_type "view").isEmpty = false := by
        rw [filter_isEmpty]; simp only [Bool.not_eq_false', List.any_eq_true]; exact ⟨g0, hg0, hgov0⟩
      simp only [group_decision, hbyp, content, view, normalize_operation, hl]
      simp only [Bool.false_eq_true, ite_false, Bool.not_true, hne]
      split <;> simp
    have hgs : step_groups f ≠ none := fun h => governed (step_groups_none h)
    refine ⟨fun hallowed => ?_, ?_⟩
    · rcases decide_cases f with h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, hn, _⟩ | ⟨_, _, hn, _⟩ | ⟨_, _, hn, _⟩
      · have := (step_bypass_some h).2; simp_all
      · rcases step_stage_some h with hd | hd <;> rw [hd] at hallowed <;> cases hallowed
      · rcases step_groups_some h with hd | ⟨hd, _⟩ | ⟨hd, _⟩ <;> rw [hd] at hallowed ⊢
        · cases hallowed
        · rfl
        · cases hallowed
      all_goals exact absurd hn hgs
    · intro g _ _ hallow
      simp only [allowed_by, List.any_eq_true, Bool.and_eq_true] at hallow
      obtain ⟨c, _, _, hscope⟩ := hallow
      unfold scope_has at hscope
      cases hm : g.standing.membership <;> simp_all [outsider_has]
  · intro hnot
    refine decide_without_groups _ (step_groups_none_iff.mpr ?_) none_none
    unfold group_decision
    cases hb : bypasses_groups f.viewer
    · have hf : (gs.filter fun g => governs g.group_type "view") = [] := by
        simp only [List.filter_eq_nil_iff]; intro g hg; simp [hnot g hg]
      simp only [content, view, normalize_operation, Bool.false_eq_true, ite_false, hf]
      cases listed <;> simp
    · rfl
  · intro hbyp
    have hb : bypasses_groups f.viewer = true := by
      rcases hbyp with h | h | h <;> simp [bypasses_groups, h]
    exact decide_without_groups _ (step_groups_none_iff.mpr (group_decision_of_bypass hb)) none_none

/-- When every governing group holding an item is private, an outsider, a pending member and an invited member never see it. -/
theorem private_group_content_hidden (f : AccessFacts) (view : f.operation = "view")
    (own_standing : Standing) (gs : List GroupStanding)
    (content : f.groups = .Read none own_standing true gs)
    (ha : f.viewer.admin = false) (hb : f.viewer.background = false)
    (hbp : has_permission f.viewer BYPASS_GROUP_ACCESS = false)
    (governed : ∃ g ∈ gs, governs g.group_type "view" = true)
    (all_private : ∀ g ∈ gs, governs g.group_type "view" = true →
      g.group_type.«private» = true
      ∧ g.standing.membership ∈ [.NotMember, .Pending, .Invited]) :
    (decide_item_access f).allowed = false := by
  obtain ⟨rule, _, _⟩ := private_groups f view own_standing true gs content
  obtain ⟨only_group, through⟩ := rule ha hb hbp rfl governed
  cases hallowed : (decide_item_access f).allowed
  · rfl
  · have hstep := only_group hallowed
    -- Group rules allowed it, so some governing group allows it.
    rcases decide_cases f with h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
    · have := (step_bypass_some h).2; simp_all
    · rcases step_stage_some h with hd | hd <;> rw [hd] at hstep <;> cases hstep
    · rcases step_groups_some h with hd | ⟨_, hg⟩ | ⟨hd, _⟩
      · rw [hd] at hstep; cases hstep
      · have hbyp : bypasses_groups f.viewer = false := by simp [bypasses_groups, ha, hb, hbp]
        simp only [group_decision, hbyp, content, view, normalize_operation, Bool.false_eq_true,
          ite_false, Bool.not_true] at hg
        split at hg
        · rename_i hany
          simp only [List.any_filter, List.any_eq_true, Bool.and_eq_true] at hany
          obtain ⟨g, hg, hgov, hallow⟩ := hany
          rcases through g hg hgov hallow with hact | hpub
          · have := (all_private g hg hgov).2; simp_all
          · have := (all_private g hg hgov).1; simp_all
        · split at hg <;> cases hg
      · rw [hd] at hstep; cases hstep
    · rw [(step_published_some h).1] at hstep; cases hstep
    · rcases step_plugins_some h with ⟨hd, _⟩ | ⟨hd, _⟩ <;> rw [hd] at hstep <;> cases hstep
    · rw [h] at hstep
      rcases step_roles_cases f with ⟨hr, _⟩ | ⟨hr, _⟩ | ⟨hr, _⟩ | ⟨hr, _⟩ <;> rw [hr] at hstep <;> cases hstep

end Trovato.Access
