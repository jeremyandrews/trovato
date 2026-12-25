import Trovato.AccessTheorems
import Trovato.PermissionsTheorems

/-!
# The composed guarantee

The access model (`Trovato.Access.decide`) takes a principal and asks the
permission model (`Trovato.Permissions.may`) for what it holds. The theorem
below puts the two together: when access is allowed, either the step that
allowed read a site permission, and that permission is one the principal's
roles grant inside its token's scope, or the one named bypass applied, or
the allowing step was one of the grants that read no site permission (a
group role's grant, a plugin's grant, or the media rule's grant to the
signed in author viewing their own media item or for a media item that an
item the viewer may view uses).
-/

namespace Trovato
open Trovato.Access Trovato.Permissions

/-- The permission the media rule's any step reads for operation `op`:
`access media overview` or `edit any media` for a view, `edit any media` for an
update, `delete any media` for a delete (`media_op`). -/
def mediaAnyReads (op perm : String) : Prop :=
  match op with
  | "view" => perm = ACCESS_MEDIA_OVERVIEW ∨ perm = EDIT_ANY_MEDIA
  | "update" | "edit" => perm = EDIT_ANY_MEDIA
  | "delete" => perm = DELETE_ANY_MEDIA
  | _ => False

/-- The permission the media rule's own step reads for operation `op`:
`edit own media` for an update, `delete own media` for a delete. The author's
view reads none. -/
def mediaOwnReads (op perm : String) : Prop :=
  match op with
  | "update" | "edit" => perm = EDIT_OWN_MEDIA
  | "delete" => perm = DELETE_OWN_MEDIA
  | _ => False

/-- The site permission `perm` is the one the allowing step `step` read, for
operation `op` on an item of type `itemType`. Steps that read no site
permission relate to none. -/
def stepReads (op itemType : String) : AccessStep → String → Prop
  | .PublishedFastPath, perm => perm = ACCESS_CONTENT
  | .RoleAny, perm => ∃ gr ∈ ROLE_GRANTS, gr.own = false ∧ perm = gr.permission op itemType
  | .RoleOwn, perm => ∃ gr ∈ ROLE_GRANTS, gr.own = true ∧ perm = gr.permission op itemType
  | .RoleOwnUnpublished, perm => perm = VIEW_OWN_UNPUBLISHED
  | .MediaAdminister, perm => perm = ADMINISTER_MEDIA
  | .MediaAny, perm => mediaAnyReads op perm
  | .MediaOwn, perm => mediaOwnReads op perm
  | .MediaCreate, perm => perm = CREATE_MEDIA
  | _, _ => False

/-- A media step reads only its own operation's permission: a delete allowed by the any step read `delete any media`, never `edit any media`, and an update allowed by the own step read `edit own media`, never `delete own media`. -/
theorem stepReads_media_by_operation (itemType : String) :
    ¬ stepReads "delete" itemType .MediaAny EDIT_ANY_MEDIA
    ∧ ¬ stepReads "delete" itemType .MediaAny ACCESS_MEDIA_OVERVIEW
    ∧ ¬ stepReads "update" itemType .MediaAny DELETE_ANY_MEDIA
    ∧ ¬ stepReads "view" itemType .MediaAny DELETE_ANY_MEDIA
    ∧ ¬ stepReads "update" itemType .MediaOwn DELETE_OWN_MEDIA
    ∧ ¬ stepReads "delete" itemType .MediaOwn EDIT_OWN_MEDIA
    ∧ ¬ stepReads "view" itemType .MediaOwn EDIT_OWN_MEDIA := by
  simp [stepReads, mediaAnyReads, mediaOwnReads, EDIT_ANY_MEDIA, DELETE_ANY_MEDIA,
    ACCESS_MEDIA_OVERVIEW, EDIT_OWN_MEDIA, DELETE_OWN_MEDIA]

/-- When the media rule allows, either the step read a site permission the
viewer holds, or it is one of the media rule's two grants that read none: the
signed in author viewing their own media item, or an item using it that the
viewer may view. -/
theorem step_media_reads (f : AccessFacts) (h : (step_media f).allowed = true) :
    (∃ perm, stepReads f.operation f.item.item_type (step_media f).step perm
        ∧ has_permission f.viewer perm = true)
    ∨ ((step_media f).step = .MediaOwn ∧ f.operation = "view"
        ∧ viewer_is_author f.viewer f.item.author_id = true)
    ∨ ((step_media f).step = .MediaUsedBy ∧ f.item.used_by_viewable = true) := by
  unfold step_media at h ⊢; split at h
  · simp [AccessDecision.deny] at h
  · rename_i hs; simp only [hs]
    unfold media_op at h ⊢; split at h <;> rename_i hop
    · unfold media_view at h ⊢; repeat' split at h
      all_goals simp_all [AccessDecision.allow, AccessDecision.deny, stepReads, mediaAnyReads, mediaOwnReads]
    · unfold media_create at h ⊢; repeat' split at h
      all_goals simp_all [AccessDecision.allow, AccessDecision.deny, stepReads, mediaAnyReads, mediaOwnReads]
    · unfold media_write at h ⊢; repeat' split at h
      all_goals simp_all [AccessDecision.allow, AccessDecision.deny, stepReads, mediaAnyReads, mediaOwnReads]
    · unfold media_write at h ⊢; repeat' split at h
      all_goals simp_all [AccessDecision.allow, AccessDecision.deny, stepReads, mediaAnyReads, mediaOwnReads]
    · unfold media_write at h ⊢; repeat' split at h
      all_goals simp_all [AccessDecision.allow, AccessDecision.deny, stepReads, mediaAnyReads, mediaOwnReads]
    · simp [AccessDecision.deny] at h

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

/-- When a principal is allowed an item, either the one administrator bypass applied, or a group role or a plugin granted it, or the media rule granted the signed in author their own media item or an item using it that the viewer may view, or the step that allowed read a site permission that the principal's roles grant within its token's scope and that `may` allows. -/
theorem access_allowed_only_by_roles_and_scope (p : Principal) (g : RoleGrants) (facts : AccessFacts)
    (allowed : (decide p g facts).allowed = true) :
    ((decide p g facts).step = .Bypass ∧ p.bypassesAccess = true)
    ∨ ((decide p g facts).step = .GroupAllow ∧ group_decision (facts.for_principal p g) = .Allow)
    ∨ ((decide p g facts).step = .PluginGrant
        ∧ (facts.for_principal p g).plugins.any (grant_reaches_item (facts.for_principal p g)) = true)
    ∨ ((decide p g facts).step = .MediaOwn ∧ facts.operation = "view"
        ∧ viewer_is_author (facts.for_principal p g).viewer facts.item.author_id = true)
    ∨ ((decide p g facts).step = .MediaUsedBy ∧ facts.item.used_by_viewable = true)
    ∨ ∃ perm, stepReads facts.operation facts.item.item_type (decide p g facts).step perm
        ∧ perm ∈ roleUnion p g ∧ p.inScope perm = true ∧ may p g perm = true := by
  let f := facts.for_principal p g
  have hd : decide p g facts = decide_item_access f := rfl
  rw [hd] at allowed ⊢
  -- The last disjunct, from a site permission the viewer holds.
  have site : ∀ perm, stepReads facts.operation facts.item.item_type (decide_item_access f).step perm →
      has_permission f.viewer perm = true →
      ((decide_item_access f).step = .Bypass ∧ p.bypassesAccess = true)
      ∨ ((decide_item_access f).step = .GroupAllow ∧ group_decision f = .Allow)
      ∨ ((decide_item_access f).step = .PluginGrant ∧ f.plugins.any (grant_reaches_item f) = true)
      ∨ ((decide_item_access f).step = .MediaOwn ∧ facts.operation = "view"
          ∧ viewer_is_author f.viewer facts.item.author_id = true)
      ∨ ((decide_item_access f).step = .MediaUsedBy ∧ facts.item.used_by_viewable = true)
      ∨ ∃ perm, stepReads facts.operation facts.item.item_type (decide_item_access f).step perm
          ∧ perm ∈ roleUnion p g ∧ p.inScope perm = true ∧ may p g perm = true :=
    fun perm hs hh => Or.inr (Or.inr (Or.inr (Or.inr (Or.inr ⟨perm, hs, viewer_has hh⟩))))
  rw [allowed_iff_step] at allowed
  rcases decide_cases f with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
  · rcases step_kind_some h with ⟨hdec, _⟩ | ⟨hdec, _⟩
    · rw [hdec] at allowed; cases allowed
    · have hm : (step_media f).allowed = true := by
        rw [step_media_allowing, ← hdec]; exact allowed
      rw [hdec]
      rcases step_media_reads f hm with ⟨perm, hs, hh⟩ | ⟨hs, hv, ha⟩ | ⟨hs, hu⟩
      · rw [← hdec] at hs ⊢; exact site perm hs hh
      · exact Or.inr (Or.inr (Or.inr (Or.inl ⟨hs, hv, ha⟩)))
      · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inl ⟨hs, hu⟩))))
  · obtain ⟨hdec, hadmin⟩ := step_bypass_some h
    exact Or.inl ⟨by rw [hdec]; rfl, hadmin⟩
  · rcases step_stage_some h with hdec | hdec <;> rw [hdec] at allowed <;> cases allowed
  · rcases step_groups_some h with hdec | ⟨hdec, hg⟩ | ⟨hdec, _⟩
    · rw [hdec] at allowed; cases allowed
    · exact Or.inr (Or.inl ⟨by rw [hdec]; rfl, hg⟩)
    · rw [hdec] at allowed; cases allowed
  · obtain ⟨hdec, _, _, _, hperm⟩ := step_published_some h
    exact site ACCESS_CONTENT (by rw [hdec]; rfl) hperm
  · rcases step_plugins_some h with ⟨hdec, _⟩ | ⟨hdec, hg, _, _⟩
    · rw [hdec] at allowed; cases allowed
    · exact Or.inr (Or.inr (Or.inl ⟨by rw [hdec]; rfl, hg⟩))
  · rw [h] at allowed site ⊢
    rcases step_roles_cases f with ⟨hr, ha⟩ | ⟨hr, _, _, ho⟩ | ⟨hr, _, _, _, _, _, hv⟩ | ⟨hr, _⟩
    · have ha' : (ROLE_GRANTS.filter (fun gr => gr.own == false)).any (fun gr =>
          has_permission f.viewer (gr.permission f.operation f.item.item_type)) = true := by
        have e : (fun gr : RoleGrant => gr.own == false) = (fun gr => !gr.own) := by
          funext gr; cases gr.own <;> rfl
        rw [e]; exact ha
      obtain ⟨perm, hs, hv⟩ := any_held ha'
      exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr ⟨perm, by rw [hr]; exact hs, hv⟩))))
    · have ho' : (ROLE_GRANTS.filter (fun gr => gr.own == true)).any (fun gr =>
          has_permission f.viewer (gr.permission f.operation f.item.item_type)) = true := by
        have e : (fun gr : RoleGrant => gr.own == true) = (fun gr => gr.own) := by
          funext gr; cases gr.own <;> rfl
        rw [e]; exact ho
      obtain ⟨perm, hs, hv⟩ := any_held ho'
      exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr ⟨perm, by rw [hr]; exact hs, hv⟩))))
    · exact site VIEW_OWN_UNPUBLISHED (by rw [hr]; rfl) hv
    · rw [hr] at allowed; cases allowed

/-- The anonymous visitor, with or without a token, is allowed an item only through a site permission the site configured for the anonymous role (inside the token's scope), a group role's grant, a plugin's grant or the media rule's grant for an item using a media item: it has no bypass and is nobody's author. -/
theorem anonymous_access_only_by_configured (t : Option (List Scope)) (g : RoleGrants)
    (facts : AccessFacts) (allowed : (decide ⟨.Anonymous, t⟩ g facts).allowed = true) :
    ((decide ⟨.Anonymous, t⟩ g facts).step = .GroupAllow)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .PluginGrant)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .MediaUsedBy)
    ∨ ∃ perm, stepReads facts.operation facts.item.item_type (decide ⟨.Anonymous, t⟩ g facts).step perm
        ∧ perm ∈ grantsOf g ANONYMOUS_ROLE_ID := by
  rcases access_allowed_only_by_roles_and_scope _ g facts allowed with
    ⟨_, hb⟩ | ⟨hs, _⟩ | ⟨hs, _⟩ | ⟨_, _, ha⟩ | ⟨hs, _⟩ | ⟨perm, hs, hu, _⟩
  · simp [Principal.bypassesAccess, Principal.isAdmin, Principal.isAdminKind] at hb
  · exact Or.inl hs
  · exact Or.inr (Or.inl hs)
  · simp [AccessFacts.for_principal, viewer_of, viewer_is_author] at ha
  · exact Or.inr (Or.inr (Or.inl hs))
  · refine Or.inr (Or.inr (Or.inr ⟨perm, hs, ?_⟩))
    simpa [roleUnion, Principal.roles] using hu

end Trovato
