import Trovato.AccessTheorems
import Trovato.PermissionsTheorems

/-!
# The composed guarantee

The access model (`Trovato.Access.decide`) takes a principal and asks the
permission model (`Trovato.Permissions.may`) for what it holds. The theorem
below puts the two together: when access is allowed, either the step that
allowed read a site permission, and that permission is one the principal's
roles grant inside its token's scope, or the one named bypass applied, or
the allowing step was one of the two the site configures outside the role
table (a group role's grant, or a plugin's grant).
-/

namespace Trovato
open Trovato.Access Trovato.Permissions

/-- The site permission `perm` is the one the allowing step `step` read, for
operation `op` on an item of type `itemType`. Steps that read no site
permission relate to none. -/
def stepReads (op itemType : String) : AccessStep → String → Prop
  | .PublishedFastPath, perm => perm = ACCESS_CONTENT
  | .RoleAny, perm => ∃ gr ∈ ROLE_GRANTS, gr.own = false ∧ perm = gr.permission op itemType
  | .RoleOwn, perm => ∃ gr ∈ ROLE_GRANTS, gr.own = true ∧ perm = gr.permission op itemType
  | .RoleOwnUnpublished, perm => perm = VIEW_OWN_UNPUBLISHED
  | _, _ => False

theorem viewer_has {p : Principal} {g : RoleGrants} {f : AccessFacts} {perm : String}
    (h : has_permission (f.for_principal p g).viewer perm = true) :
    perm ∈ roleUnion p g ∧ p.inScope perm = true ∧ may p g perm = true := by
  have hm : perm ∈ heldPermissions p g := by
    simpa [has_permission, AccessFacts.for_principal, viewer_of] using h
  have he := (mem_heldPermissions p g perm).mp hm
  have hr := mem_effective.mp he
  refine ⟨hr.1, hr.2, ?_⟩
  simp only [heldPermissions, List.mem_filter] at hm
  exact hm.2

theorem any_held {p : Principal} {g : RoleGrants} {f : AccessFacts} {own : Bool}
    (h : (ROLE_GRANTS.filter (fun gr => gr.own == own)).any (fun gr =>
      has_permission (f.for_principal p g).viewer (gr.permission f.operation f.item.item_type)) = true) :
    ∃ perm, (∃ gr ∈ ROLE_GRANTS, gr.own = own ∧ perm = gr.permission f.operation f.item.item_type)
      ∧ perm ∈ roleUnion p g ∧ p.inScope perm = true ∧ may p g perm = true := by
  simp only [List.any_eq_true, List.mem_filter, beq_iff_eq] at h
  obtain ⟨gr, ⟨hm, ho⟩, hh⟩ := h
  exact ⟨_, ⟨gr, hm, ho, rfl⟩, viewer_has hh⟩

/-- When a principal is allowed an item, either the one administrator bypass applied, or a group role or a plugin granted it, or the step that allowed read a site permission that the principal's roles grant within its token's scope and that `may` allows. -/
theorem access_allowed_only_by_roles_and_scope (p : Principal) (g : RoleGrants) (facts : AccessFacts)
    (allowed : (decide p g facts).allowed = true) :
    ((decide p g facts).step = .Bypass ∧ p.bypassesAccess = true)
    ∨ ((decide p g facts).step = .GroupAllow ∧ group_decision (facts.for_principal p g) = .Allow)
    ∨ ((decide p g facts).step = .PluginGrant
        ∧ (facts.for_principal p g).plugins.any (grant_reaches_item (facts.for_principal p g)) = true)
    ∨ ∃ perm, stepReads facts.operation facts.item.item_type (decide p g facts).step perm
        ∧ perm ∈ roleUnion p g ∧ p.inScope perm = true ∧ may p g perm = true := by
  let f := facts.for_principal p g
  have hd : decide p g facts = decide_item_access f := rfl
  have hop : f.operation = facts.operation := rfl
  have hty : f.item.item_type = facts.item.item_type := rfl
  rw [hd] at allowed ⊢
  rw [allowed_iff_step] at allowed
  rcases decide_cases f with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
  · rw [(step_kind_some h).1] at allowed; cases allowed
  · obtain ⟨hdec, hadmin⟩ := step_bypass_some h
    exact Or.inl ⟨by rw [hdec]; rfl, hadmin⟩
  · rcases step_stage_some h with hdec | hdec <;> rw [hdec] at allowed <;> cases allowed
  · rcases step_groups_some h with hdec | ⟨hdec, hg⟩ | ⟨hdec, _⟩
    · rw [hdec] at allowed; cases allowed
    · exact Or.inr (Or.inl ⟨by rw [hdec]; rfl, hg⟩)
    · rw [hdec] at allowed; cases allowed
  · obtain ⟨hdec, _, _, _, hperm⟩ := step_published_some h
    refine Or.inr (Or.inr (Or.inr ⟨ACCESS_CONTENT, ?_, viewer_has hperm⟩))
    rw [hdec]; rfl
  · rcases step_plugins_some h with ⟨hdec, _⟩ | ⟨hdec, hg, _, _⟩
    · rw [hdec] at allowed; cases allowed
    · exact Or.inr (Or.inr (Or.inl ⟨by rw [hdec]; rfl, hg⟩))
  · rw [h] at allowed ⊢
    rcases step_roles_cases f with ⟨hr, ha⟩ | ⟨hr, _, _, ho⟩ | ⟨hr, _, _, _, _, _, hv⟩ | ⟨hr, _⟩
    · have ha' : (ROLE_GRANTS.filter (fun gr => gr.own == false)).any (fun gr =>
          has_permission f.viewer (gr.permission f.operation f.item.item_type)) = true := by
        have e : (fun gr : RoleGrant => gr.own == false) = (fun gr => !gr.own) := by
          funext gr; cases gr.own <;> rfl
        rw [e]; exact ha
      obtain ⟨perm, hs, hrest⟩ := any_held ha'
      refine Or.inr (Or.inr (Or.inr ⟨perm, ?_, hrest⟩))
      rw [hr]; exact hs
    · have ho' : (ROLE_GRANTS.filter (fun gr => gr.own == true)).any (fun gr =>
          has_permission f.viewer (gr.permission f.operation f.item.item_type)) = true := by
        have e : (fun gr : RoleGrant => gr.own == true) = (fun gr => gr.own) := by
          funext gr; cases gr.own <;> rfl
        rw [e]; exact ho
      obtain ⟨perm, hs, hrest⟩ := any_held ho'
      refine Or.inr (Or.inr (Or.inr ⟨perm, ?_, hrest⟩))
      rw [hr]; exact hs
    · refine Or.inr (Or.inr (Or.inr ⟨VIEW_OWN_UNPUBLISHED, ?_, viewer_has hv⟩))
      rw [hr]; rfl
    · rw [hr] at allowed; cases allowed

/-- The anonymous visitor, with or without a token, is allowed an item only through a site permission the site configured for the anonymous role (inside the token's scope), a group role's grant or a plugin's grant: it has no bypass. -/
theorem anonymous_access_only_by_configured (t : Option (List Scope)) (g : RoleGrants)
    (facts : AccessFacts) (allowed : (decide ⟨.Anonymous, t⟩ g facts).allowed = true) :
    ((decide ⟨.Anonymous, t⟩ g facts).step = .GroupAllow)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .PluginGrant)
    ∨ ∃ perm, stepReads facts.operation facts.item.item_type (decide ⟨.Anonymous, t⟩ g facts).step perm
        ∧ perm ∈ grantsOf g ANONYMOUS_ROLE_ID := by
  rcases access_allowed_only_by_roles_and_scope _ g facts allowed with
    ⟨_, hb⟩ | ⟨hs, _⟩ | ⟨hs, _⟩ | ⟨perm, hs, hu, _⟩
  · simp [Principal.bypassesAccess, Principal.isAdmin, Principal.isAdminKind] at hb
  · exact Or.inl hs
  · exact Or.inr (Or.inl hs)
  · refine Or.inr (Or.inr ⟨perm, hs, ?_⟩)
    simpa [roleUnion, Principal.roles] using hu

end Trovato
