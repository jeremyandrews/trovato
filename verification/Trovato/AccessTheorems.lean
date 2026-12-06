import Trovato.Access

/-!
# What the item access rule guarantees

Theorems about `Trovato.Access.decide_item_access`, the model of the Rust
`decide_item_access`. Each is proven by the Lean kernel from the
definitions in `Trovato/Access.lean`. The differential test checks that the
Rust function gives the same answer as the model on generated facts; that is
testing, not a proof that the two are equal. `verification/README.md` says each in plain words.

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

/-- On an unpublished item, a plugin grant reaches it exactly when some plugin
answers the explicit unpublished grant: a plain Grant does not (B411). -/
theorem grant_reaches_unpublished {f : AccessFacts} (h : f.item.published = false) :
    f.plugins.any (grant_reaches_item f) = true ↔ .GrantUnpublished ∈ f.plugins := by
  simp only [List.any_eq_true]
  constructor
  · rintro ⟨v, hv, hr⟩
    cases v <;> simp_all [grant_reaches_item]
  · intro hu; exact ⟨_, hu, rfl⟩

theorem step_plugins_some {f d} (h : step_plugins f = some d) :
    (d = deny .PluginDeny ∧ .Deny ∈ f.plugins)
    ∨ (d = allow .PluginGrant ∧ f.plugins.any (grant_reaches_item f) = true ∧ .Deny ∉ f.plugins
        ∧ plugin_grant_counts f = true) := by
  unfold step_plugins at h; split at h
  · simp_all
  · split at h <;> simp_all

theorem step_plugins_none {f} (h : step_plugins f = none) :
    .Deny ∉ f.plugins
    ∧ ¬(f.plugins.any (grant_reaches_item f) = true ∧ plugin_grant_counts f = true) := by
  unfold step_plugins at h
  split at h
  · simp at h
  · split at h
    · simp at h
    · rename_i hd hg
      exact ⟨by simpa using hd, fun ⟨a, b⟩ => hg (by simp [a, b])⟩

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
    (no_plugin_grant : ¬(f.plugins.any (grant_reaches_item f) = true ∧ .Deny ∉ f.plugins
      ∧ plugin_grant_counts f = true))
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
        ∧ .GrantUnpublished ∈ f.plugins ∧ .Deny ∉ f.plugins ∧ group_decision f = .Ungoverned)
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
      · right; right; left; rw [hd]
        exact ⟨rfl, (grant_reaches_unpublished unpublished).mp hgr, hdn, step_groups_none hg⟩
    · rw [h] at hallowed ⊢
      rcases step_roles_cases f with ⟨hr, ha⟩ | ⟨hr, _, ⟨hau, hid⟩, ho⟩ | ⟨hr, _, ⟨hau, hid⟩, _, _, _, hv⟩ | ⟨hr, _⟩
      · right; right; right; left; rw [hr]; exact ⟨rfl, (any_grant_view view).mp ha⟩
      · right; right; right; right; left; rw [hr]; exact ⟨rfl, hau, hid, (own_grant_view view).mp ho⟩
      · right; right; right; right; right; rw [hr]; exact ⟨rfl, hau, hid, hv⟩
      · rw [hr] at hallowed; simp [deny] at hallowed
  · rintro (⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩) <;> exact allowed_of_step h rfl

/-- An anonymous visitor with no plugin unpublished grant, no group allow and no `view any` permission never sees an unpublished item. -/
theorem anonymous_never_sees_unpublished (f : AccessFacts) (view : f.operation = "view")
    (unpublished : f.item.published = false) (anon : anonymous f.viewer)
    (no_plugin_grant : .GrantUnpublished ∉ f.plugins) (no_group_allow : group_decision f ≠ .Allow)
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

theorem step_groups_of_allow {f : AccessFacts} (h : group_decision f = .Allow) :
    step_groups f = some (allow .GroupAllow) := by
  unfold step_groups
  split
  · rename_i hu
    simp only [Bool.and_eq_true, Bool.not_eq_true'] at hu
    have : group_decision f = .Deny := by
      unfold group_decision
      cases hfg : f.groups
      · simp [hu.2]
      · simp [hfg, GroupAccessFacts.is_unreadable] at hu
    rw [this] at h; cases h
  · rw [h]

/-- Viewing an unpublished item is allowed whenever the facts open one of the six ways in and no earlier step closes it: the converse of `unpublished_view`, read from the facts alone. -/
theorem unpublished_view_allowed_when (f : AccessFacts) (view : f.operation = "view")
    (unpublished : f.item.published = false)
    (opens :
      -- Bypass: the administrator or the background principal.
      (f.viewer.admin = true ∨ f.viewer.background = true)
      ∨ (f.stage ≠ .Missing ∧ ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false)
        -- GroupAllow: a governing group grants the view.
        ∧ (group_decision f = .Allow
          ∨ (group_decision f = .Ungoverned ∧ .Deny ∉ f.plugins
            -- PluginGrant: a plugin grants it with the unpublished grant.
            ∧ (.GrantUnpublished ∈ f.plugins
              -- RoleAny.
              ∨ has_permission f.viewer "view any content" = true
              ∨ has_permission f.viewer ("view any " ++ f.item.item_type) = true
              ∨ has_permission f.viewer ("view " ++ f.item.item_type ++ " content") = true
              -- RoleOwn and RoleOwnUnpublished: the signed in author.
              ∨ (f.viewer.authenticated = true ∧ f.viewer.id = f.item.author_id
                ∧ (has_permission f.viewer "view own content" = true
                  ∨ has_permission f.viewer ("view own " ++ f.item.item_type) = true
                  ∨ has_permission f.viewer VIEW_OWN_UNPUBLISHED = true))))))) :
    (decide_item_access f).allowed = true := by
  rcases opens with hb | ⟨found, hint, hg | ⟨hu, hnd, hrest⟩⟩
  · rw [decide_eq]
    have : step_bypass f = some (allow .Bypass) := by
      unfold step_bypass; rcases hb with h | h <;> simp [h]
    rw [this]; rfl
  · by_cases hb : f.viewer.admin = true ∨ f.viewer.background = true
    · rw [decide_eq]
      have : step_bypass f = some (allow .Bypass) := by
        unfold step_bypass; rcases hb with h | h <;> simp [h]
      rw [this]; rfl
    · have hbn : step_bypass f = none := step_bypass_none.mpr (by
        cases ha : f.viewer.admin <;> cases hbg : f.viewer.background <;> simp_all)
      rw [decide_eq, hbn, step_stage_none_of found hint, step_groups_of_allow hg]; rfl
  · by_cases hb : f.viewer.admin = true ∨ f.viewer.background = true
    · rw [decide_eq]
      have : step_bypass f = some (allow .Bypass) := by
        unfold step_bypass; rcases hb with h | h <;> simp [h]
      rw [this]; rfl
    · have hbn : step_bypass f = none := step_bypass_none.mpr (by
        cases ha : f.viewer.admin <;> cases hbg : f.viewer.background <;> simp_all)
      have hpub : step_published f = none :=
        step_published_none_of (fun ⟨_, _, h, _⟩ => by simp [unpublished] at h)
      rw [decide_eq, hbn, step_stage_none_of found hint, step_groups_none_iff.mpr hu, hpub]
      by_cases hgr : PluginVerdict.GrantUnpublished ∈ f.plugins
      · have hr := (grant_reaches_unpublished unpublished).mpr hgr
        have : step_plugins f = some (allow .PluginGrant) := by
          simp [step_plugins, plugin_grant_counts, hnd, hr, view]
        rw [this]; rfl
      · have hr : f.plugins.any (grant_reaches_item f) = false := by
          cases h : f.plugins.any (grant_reaches_item f)
          · rfl
          · exact absurd ((grant_reaches_unpublished unpublished).mp h) hgr
        have hpl : step_plugins f = none := by
          simp [step_plugins, hnd, hr]
        rw [hpl]
        simp only
        have hrest' := hrest.resolve_left hgr
        rcases step_roles_cases f with ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, hany, hown⟩
        · rw [h]; rfl
        · rw [h]; rfl
        · rw [h]; rfl
        · exfalso
          rcases hrest' with h1 | h1 | h1 | ⟨hau, hid, hperm⟩
          · have := (any_grant_view view).mpr (Or.inl h1); simp_all
          · have := (any_grant_view view).mpr (Or.inr (Or.inl h1)); simp_all
          · have := (any_grant_view view).mpr (Or.inr (Or.inr h1)); simp_all
          · obtain ⟨ho, hn⟩ := hown ⟨hau, hid⟩
            rcases hperm with h2 | h2 | h2
            · have := (own_grant_view view).mpr (Or.inl h2); simp_all
            · have := (own_grant_view view).mpr (Or.inr h2); simp_all
            · exact hn ⟨view, unpublished, h2⟩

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

/-- Private groups: a view of grouped content (an item that is not itself a group) by a viewer who does not skip group rules is allowed only by group rules, through a group where the viewer is an active member or whose type is not private; a type that does not govern view hides nothing, and a viewer who skips group rules is not affected by groups at all. An item that is itself a group is decided by its own type alone (`group_item_ignores_enclosing_groups`). -/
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

/-- An item that is itself a group is decided by its own type's rules alone: which groups it is listed in, and whether it is listed as content, change nothing. -/
theorem group_item_ignores_enclosing_groups (f : AccessFacts) (t : GroupTypeFacts)
    (own_standing : Standing) (listed listed' : Bool) (gs gs' : List GroupStanding)
    (group_item : f.groups = .Read (some t) own_standing listed gs) :
    decide_item_access f
      = decide_item_access { f with groups := .Read (some t) own_standing listed' gs' } := by
  have hg : step_groups f
      = step_groups { f with groups := .Read (some t) own_standing listed' gs' } := by
    unfold step_groups group_decision
    rw [group_item]; rfl
  rw [decide_eq f, decide_eq { f with groups := .Read (some t) own_standing listed' gs' }, hg]; rfl

/-- So a private group does not hide a group item listed in it: a published group whose own type does not govern `view` is seen by an outsider with `access content`. -/
theorem private_group_does_not_hide_a_group_item :
    ∃ f : AccessFacts, f.operation = "view" ∧ bypasses_groups f.viewer = false
      ∧ (∃ s gs, f.groups = .Read (some
          { machine_name := "club", «private» := false, governs := [], roles := [] }) s true gs
        ∧ ∀ g ∈ gs, g.group_type.«private» = true ∧ governs g.group_type "view" = true
          ∧ g.standing.membership = .NotMember)
      ∧ (decide_item_access f).allowed = true := by
  let team : GroupTypeFacts :=
    { machine_name := "team", «private» := true, governs := ["view"], roles := [] }
  let f : AccessFacts :=
    { operation := "view",
      viewer := { id := "u", authenticated := true, admin := false, background := false,
                  permissions := [ACCESS_CONTENT], site_roles := [] },
      item := { id := "i", item_type := "club", author_id := "a", published := true },
      stage := .Found "live" .Public,
      groups := .Read (some { machine_name := "club", «private» := false, governs := [],
                              roles := [] })
        ⟨.NotMember, []⟩ true [⟨team, ⟨.NotMember, []⟩⟩],
      plugins := [] }
  exact ⟨f, rfl, by decide, ⟨_, _, rfl, by simp [team, governs]⟩, by decide⟩

/-! ## Theorem 6: more grants never take access away -/

/-- Two lists of the same length, related element by element (core Lean
has no `Pointwise`). -/
inductive Pointwise {α β} (R : α → β → Prop) : List α → List β → Prop
  | nil : Pointwise R [] []
  | cons {a b l l'} : R a b → Pointwise R l l' → Pointwise R (a :: l) (b :: l')

/-- `s'` is `s` with the same membership and more individual group roles. -/
def Standing.le (s s' : Standing) : Prop :=
  s'.membership = s.membership ∧ ∀ r ∈ s.roles, r ∈ s'.roles

/-- `g'` is `g`, a group of the same type, with more individual group roles. -/
def GroupStanding.le (g g' : GroupStanding) : Prop :=
  g'.group_type = g.group_type ∧ g.standing.le g'.standing

/-- The same group facts, with more individual group roles in each group. -/
def GroupAccessFacts.le : GroupAccessFacts → GroupAccessFacts → Prop
  | .Unreadable, .Unreadable => True
  | .Read ot os lc gs, .Read ot' os' lc' gs' =>
    ot' = ot ∧ os.le os' ∧ lc' = lc ∧ Pointwise GroupStanding.le gs gs'
  | _, _ => False

/-- `f'` is `f` with more grants for the viewer: more site permissions, more
site roles (and so more outsider and insider group roles) and more
individual group roles. Nothing else differs. -/
structure MoreGrants (f f' : AccessFacts) : Prop where
  operation : f'.operation = f.operation
  item : f'.item = f.item
  stage : f'.stage = f.stage
  plugins : f'.plugins = f.plugins
  id : f'.viewer.id = f.viewer.id
  authenticated : f'.viewer.authenticated = f.viewer.authenticated
  admin : f'.viewer.admin = f.viewer.admin
  background : f'.viewer.background = f.viewer.background
  permissions : ∀ p ∈ f.viewer.permissions, p ∈ f'.viewer.permissions
  site_roles : ∀ r ∈ f.viewer.site_roles, r ∈ f'.viewer.site_roles
  groups : f.groups.le f'.groups

theorem forall2_any {α β} {R : α → β → Prop} {p : α → Bool} {q : β → Bool} :
    ∀ {l : List α} {l' : List β}, Pointwise R l l' →
      (∀ a b, R a b → p a = true → q b = true) → l.any p = true → l'.any q = true
  | _, _, .nil, _, h => by simp at h
  | _, _, .cons hab rest, hpq, h => by
    simp only [List.any_cons, Bool.or_eq_true] at h ⊢
    rcases h with h | h
    · exact Or.inl (hpq _ _ hab h)
    · exact Or.inr (forall2_any rest hpq h)

theorem forall2_any_eq {α β} {R : α → β → Prop} {p : α → Bool} {q : β → Bool}
    {l : List α} {l' : List β} (h : Pointwise R l l') (hpq : ∀ a b, R a b → p a = q b) :
    l.any p = l'.any q := by
  induction h with
  | nil => rfl
  | cons hab _ ih => simp [List.any_cons, hpq _ _ hab, ih]

section more
variable {f f' : AccessFacts} (m : MoreGrants f f')
include m

theorem MoreGrants.has_mono {p : String} (h : has_permission f.viewer p = true) :
    has_permission f'.viewer p = true := by
  simp only [has_permission, List.contains_iff_mem] at h ⊢; exact m.permissions _ h

theorem MoreGrants.holds_mono {r : String} (h : holds_site_role f.viewer r = true) :
    holds_site_role f'.viewer r = true := by
  simp only [holds_site_role, implied_site_role, m.authenticated, Bool.or_eq_true, beq_iff_eq,
    List.contains_iff_mem] at h ⊢
  rcases h with h | h
  · exact Or.inl h
  · exact Or.inr (m.site_roles _ h)

theorem MoreGrants.mapped_mono {t : GroupTypeFacts} {s : RoleScope} {p : String}
    (h : mapped_has t f.viewer s p = true) : mapped_has t f'.viewer s p = true := by
  simp only [mapped_has, List.any_eq_true, Bool.and_eq_true] at h ⊢
  obtain ⟨r, hr, ⟨hs, ⟨x, hx, hh⟩⟩, hg⟩ := h
  exact ⟨r, hr, ⟨hs, ⟨x, hx, m.holds_mono hh⟩⟩, hg⟩

theorem MoreGrants.scope_mono {t : GroupTypeFacts} {s s' : Standing} {p : String} (hs : s.le s')
    (h : scope_has t f.viewer s p = true) : scope_has t f'.viewer s' p = true := by
  obtain ⟨hmem, hroles⟩ := hs
  unfold scope_has at h ⊢
  rw [hmem]
  by_cases ha : s.membership = .Active
  · simp only [ha, bne_self_eq_false, Bool.false_eq_true, ite_false, insider_has,
      Bool.or_eq_true, List.any_eq_true] at h ⊢
    rcases h with h | ⟨r, hr, hi⟩
    · exact Or.inl (m.mapped_mono h)
    · exact Or.inr ⟨r, hroles r hr, hi⟩
  · have hne : (s.membership != .Active) = true := by simp [ha]
    simp only [hne, ite_true, outsider_has, Bool.and_eq_true] at h ⊢
    exact ⟨h.1, m.mapped_mono h.2⟩

theorem MoreGrants.meets_eq (c : Cond) : meets f' c = meets f c := by
  have hi := m.item; have ha := m.authenticated; have hid := m.id
  cases c <;> simp only [meets, hi, ha, hid]

theorem MoreGrants.allowed_by_mono {t : GroupTypeFacts} {s s' : Standing} {cs : List Clause}
    (hs : s.le s') (h : allowed_by f t s cs = true) : allowed_by f' t s' cs = true := by
  simp only [allowed_by, List.any_eq_true, Bool.and_eq_true, List.all_eq_true] at h ⊢
  obtain ⟨c, hc, hconds, hscope⟩ := h
  exact ⟨c, hc, fun x hx => by rw [m.meets_eq]; exact hconds x hx, m.scope_mono hs hscope⟩

/-- Group rules, for viewers who both do or both do not skip them: more
grants keep an Allow and never govern what was ungoverned. -/
theorem MoreGrants.group_decision_mono
    (hb : bypasses_groups f'.viewer = bypasses_groups f.viewer) :
    (Trovato.Access.group_decision f = .Allow → Trovato.Access.group_decision f' = .Allow)
    ∧ (Trovato.Access.group_decision f = .Ungoverned
        → Trovato.Access.group_decision f' = .Ungoverned) := by
  have hg := m.groups
  unfold Trovato.Access.group_decision
  rw [hb, m.operation]
  cases bypasses_groups f.viewer
  · simp only [Bool.false_eq_true, ite_false]
    cases hfg : f.groups <;> cases hfg' : f'.groups <;>
      simp only [hfg, hfg', GroupAccessFacts.le] at hg
    · simp
    · obtain ⟨hot, hos, hlc, hgs⟩ := hg
      subst hot hlc
      cases normalize_operation f.operation with
      | none => simp
      | some op =>
        simp only
        split
        · rename_i t _
          split
          · simp
          · simp only [verdict]
            constructor
            · intro h; split at h
              · rename_i ha; simp [m.allowed_by_mono hos ha]
              · cases h
            · intro h; split at h <;> cases h
        · split
          · simp
          · simp only [List.any_filter, filter_isEmpty]
            have e1 := forall2_any_eq (p := fun (g : GroupStanding) => governs g.group_type op)
              (q := fun (g : GroupStanding) => governs g.group_type op) hgs (fun a b hab => by rw [hab.1])
            constructor
            · intro h; split at h
              · rename_i ha
                have := forall2_any (q := fun (g : GroupStanding) => governs g.group_type op &&
                    Trovato.Access.allowed_by f' g.group_type g.standing (content_clauses op)) hgs
                  (fun a b hab hp => by
                    simp only [Bool.and_eq_true] at hp ⊢
                    rw [hab.1]; exact ⟨hp.1, m.allowed_by_mono hab.2 hp.2⟩) ha
                simp [this]
              · split at h <;> cases h
            · intro h; split at h
              · cases h
              · rename_i hn; split at h
                · rename_i he
                  rw [e1] at he
                  have : ¬ ((‹List GroupStanding›).any fun (g : GroupStanding) =>
                      governs g.group_type op && Trovato.Access.allowed_by f' g.group_type
                        g.standing (content_clauses op)) = true := by
                    intro hc
                    simp only [List.any_eq_true, Bool.and_eq_true] at hc
                    obtain ⟨g, hgm, hgv, _⟩ := hc
                    simp only [Bool.not_eq_true', List.any_eq_false] at he
                    exact absurd hgv (by simp [he g hgm])
                  simp [this, he]
                · cases h
  · simp
theorem MoreGrants.bypasses_mono (h : bypasses_groups f.viewer = true) :
    bypasses_groups f'.viewer = true := by
  simp only [bypasses_groups, Bool.or_eq_true, m.admin, m.background] at h ⊢
  rcases h with (h | h) | h
  · exact Or.inl (Or.inl h)
  · exact Or.inl (Or.inr h)
  · exact Or.inr (m.has_mono h)

theorem MoreGrants.bypass_eq : step_bypass f' = step_bypass f := by
  unfold step_bypass; rw [m.admin, m.background]

theorem MoreGrants.stage_eq : step_stage f' = step_stage f := by
  unfold step_stage; rw [m.stage, m.authenticated]

theorem MoreGrants.plugins_eq : step_plugins f' = step_plugins f := by
  have hr : grant_reaches_item f' = grant_reaches_item f := by
    funext v; cases v <;> simp [grant_reaches_item, m.item]
  unfold step_plugins plugin_grant_counts; rw [m.plugins, m.operation, m.authenticated, hr]

theorem MoreGrants.published_mono {d} (h : step_published f = some d) :
    step_published f' = some d := by
  obtain ⟨hd, hop, hint, hpub, hac⟩ := step_published_some h
  have hac' := m.has_mono hac
  subst hd
  simp [step_published, m.operation, m.stage, m.item, hop, hint, hpub, hac']

theorem MoreGrants.groups_none (h : step_groups f = none) : step_groups f' = none := by
  apply step_groups_none_iff.mpr
  cases hb' : bypasses_groups f'.viewer
  · have hb : bypasses_groups f.viewer = false := by
      cases hb : bypasses_groups f.viewer
      · rfl
      · rw [m.bypasses_mono hb] at hb'; cases hb'
    exact (m.group_decision_mono (by rw [hb, hb'])).2 (step_groups_none h)
  · exact group_decision_of_bypass hb'

theorem MoreGrants.any_grant_mono (h : any_grant f = true) : any_grant f' = true := by
  simp only [any_grant, List.any_eq_true, m.operation, m.item] at h ⊢
  obtain ⟨g, hg, hh⟩ := h; exact ⟨g, hg, m.has_mono hh⟩

theorem MoreGrants.own_grant_mono (h : own_grant f = true) : own_grant f' = true := by
  simp only [own_grant, List.any_eq_true, m.operation, m.item] at h ⊢
  obtain ⟨g, hg, hh⟩ := h; exact ⟨g, hg, m.has_mono hh⟩

theorem MoreGrants.roles_mono (h : (step_roles f).allowed = true) :
    (step_roles f').allowed = true := by
  have ha : is_author f' ↔ is_author f := by simp [is_author, m.authenticated, m.id, m.item]
  rcases step_roles_cases f with ⟨_, hany⟩ | ⟨_, _, hau, hown⟩ | ⟨_, _, hau, _, hop, hpub, hv⟩ | ⟨hr, _⟩
  · have := m.any_grant_mono hany
    rcases step_roles_cases f' with ⟨hr', _⟩ | ⟨hr', _⟩ | ⟨hr', _⟩ | ⟨_, hn, _⟩
    · rw [hr']; rfl
    · rw [hr']; rfl
    · rw [hr']; rfl
    · simp_all
  · have := m.own_grant_mono hown
    rcases step_roles_cases f' with ⟨hr', _⟩ | ⟨hr', _⟩ | ⟨hr', _⟩ | ⟨_, _, hn⟩
    · rw [hr']; rfl
    · rw [hr']; rfl
    · rw [hr']; rfl
    · have := (hn (ha.mpr hau)).1; simp_all
  · have hv' := m.has_mono hv
    rcases step_roles_cases f' with ⟨hr', _⟩ | ⟨hr', _⟩ | ⟨hr', _⟩ | ⟨_, _, hn⟩
    · rw [hr']; rfl
    · rw [hr']; rfl
    · rw [hr']; rfl
    · exact absurd ⟨by rw [m.operation]; exact hop, by rw [m.item]; exact hpub, hv'⟩
        (hn (ha.mpr hau)).2
  · rw [hr] at h; cases h

end more

/-- More grants never take access away: a viewer with more site permissions, site roles or group roles is allowed whatever they were allowed, except that gaining `bypass group access` skips group rules, so an item that only a group allowed may then be denied. -/
theorem more_grants_never_deny (f f' : AccessFacts) (more : MoreGrants f f')
    (allowed : (decide_item_access f).allowed = true) :
    (decide_item_access f').allowed = true
    ∨ ((decide_item_access f).step = .GroupAllow
        ∧ has_permission f.viewer BYPASS_GROUP_ACCESS = false
        ∧ has_permission f'.viewer BYPASS_GROUP_ACCESS = true) := by
  have m := more
  -- Once `f` passes steps 1 to 3, so does `f'`; if the fast path then
  -- allows `f'`, it is allowed.
  have past_groups : step_bypass f = none → step_stage f = none → step_groups f = none →
      (step_published f' = none → (decide_item_access f').allowed = true) →
      (decide_item_access f').allowed = true := by
    intro hb hs hg k
    cases hp' : step_published f'
    · exact k hp'
    · rename_i d'
      have : decide_item_access f' = d' := by
        rw [decide_eq, m.bypass_eq, hb, m.stage_eq, hs, m.groups_none hg, hp']
      rw [this, (step_published_some hp').1]; rfl
  rcases decide_cases f with h | ⟨hb, h⟩ | ⟨hb, hs, h⟩ | ⟨hb, hs, hg, h⟩ | ⟨hb, hs, hg, hp, h⟩ | ⟨hb, hs, hg, hp, hpl, h⟩
  · left
    have : decide_item_access f' = decide_item_access f := by rw [decide_eq f', m.bypass_eq, h]
    rw [this]; exact allowed
  · rcases step_stage_some h with hd | hd <;> rw [hd] at allowed <;> cases allowed
  · rcases step_groups_some h with hd | ⟨hd, hgd⟩ | ⟨hd, _⟩
    · rw [hd] at allowed; cases allowed
    · have hbf : bypasses_groups f.viewer = false := by
        cases hbf : bypasses_groups f.viewer
        · rfl
        · rw [group_decision_of_bypass hbf] at hgd; cases hgd
      cases hbf' : bypasses_groups f'.viewer
      · left
        have hgd' := (m.group_decision_mono (by rw [hbf, hbf'])).1 hgd
        have hsg' : step_groups f' = some (allow .GroupAllow) := by
          unfold step_groups
          split
          · rename_i hu
            simp only [Bool.and_eq_true, Bool.not_eq_true'] at hu
            have : group_decision f' = .Deny := by
              unfold group_decision
              cases hfg : f'.groups
              · simp [hu.2]
              · simp [hfg, GroupAccessFacts.is_unreadable] at hu
            rw [this] at hgd'; cases hgd'
          · rw [hgd']
        have : decide_item_access f' = allow .GroupAllow := by
          rw [decide_eq, m.bypass_eq, hb, m.stage_eq, hs, hsg']
        rw [this]; rfl
      · right
        simp only [bypasses_groups, Bool.or_eq_false_iff, Bool.or_eq_true, m.admin,
          m.background] at hbf hbf'
        refine ⟨by rw [hd]; rfl, hbf.2, ?_⟩
        rcases hbf' with (h1 | h1) | h1
        · rw [hbf.1.1] at h1; cases h1
        · rw [hbf.1.2] at h1; cases h1
        · exact h1
    · rw [hd] at allowed; cases allowed
  · left
    have : decide_item_access f' = decide_item_access f := by
      rw [decide_eq f', m.bypass_eq, hb, m.stage_eq, hs, m.groups_none hg, m.published_mono h]
    rw [this]; exact allowed
  · left
    refine past_groups hb hs hg fun hp' => ?_
    have : decide_item_access f' = decide_item_access f := by
      rw [decide_eq f', m.bypass_eq, hb, m.stage_eq, hs, m.groups_none hg, hp', m.plugins_eq, h]
    rw [this]; exact allowed
  · left
    refine past_groups hb hs hg fun hp' => ?_
    have : decide_item_access f' = step_roles f' := by
      rw [decide_eq f', m.bypass_eq, hb, m.stage_eq, hs, m.groups_none hg, hp', m.plugins_eq, hpl]
    rw [this]; rw [h] at allowed; exact m.roles_mono allowed

/-- The exception in `more_grants_never_deny` is real: gaining `bypass group access` can take away a view that only a group allowed. -/
theorem bypass_group_access_can_deny :
    ∃ f f', MoreGrants f f' ∧ (decide_item_access f).allowed = true
      ∧ (decide_item_access f').allowed = false := by
  let club : GroupTypeFacts :=
    { machine_name := "club", «private» := false, governs := ["view"],
      roles := [{ name := "visitor", scope := .Outsider, site_roles := [AUTHENTICATED_ROLE],
                  admin := false, permissions := ["view content"] }] }
  let g : GroupStanding := { group_type := club, standing := ⟨.NotMember, []⟩ }
  let f : AccessFacts :=
    { operation := "view",
      viewer := { id := "u", authenticated := true, admin := false, background := false,
                  permissions := [], site_roles := [] },
      item := { id := "i", item_type := "page", author_id := "a", published := true },
      stage := .Found "live" .Public,
      groups := .Read none ⟨.NotMember, []⟩ true [g],
      plugins := [] }
  let f' : AccessFacts :=
    { f with viewer := { f.viewer with permissions := [BYPASS_GROUP_ACCESS] } }
  refine ⟨f, f', ?_, by decide, by decide⟩
  exact { operation := rfl, item := rfl, stage := rfl, plugins := rfl, id := rfl,
          authenticated := rfl, admin := rfl, background := rfl,
          permissions := by simp [f], site_roles := by simp [f],
          groups := ⟨rfl, ⟨rfl, by simp⟩, rfl, .cons ⟨rfl, ⟨rfl, by simp [g]⟩⟩ .nil⟩ }

end Trovato.Access
