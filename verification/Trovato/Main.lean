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
group role's grant, a plugin's grant, the media rule's grant to the
signed in author viewing their own media item or for a media item that an
item the viewer may view uses, or the comment rule's grant of a view of a
published comment, or of their own to its signed in author, on an item the
viewer may view, or its plugin's grant).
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

/-- The permission the comment rule's any step reads for operation `op`:
`edit any comment` for an update, `delete any comment` for a delete. -/
def commentAnyReads (op perm : String) : Prop :=
  match op with
  | "update" | "edit" => perm = EDIT_ANY_COMMENT
  | "delete" => perm = DELETE_ANY_COMMENT
  | _ => False

/-- The permission the comment rule's own step reads for operation `op`:
`edit own comments` for an update, `delete own comments` for a delete. The
author's view reads none. -/
def commentOwnReads (op perm : String) : Prop :=
  match op with
  | "update" | "edit" => perm = EDIT_OWN_COMMENTS
  | "delete" => perm = DELETE_OWN_COMMENTS
  | _ => False

/-- The permission the tag rule's term step reads for operation `op`: its term
permission (`create category terms`, `edit category terms`, `delete category
terms`). -/
def tagTermReads (op perm : String) : Prop := term_permission op = some perm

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
  | .CommentAdminister, perm => perm = ADMINISTER_COMMENTS
  | .CommentAny, perm => commentAnyReads op perm
  | .CommentOwn, perm => commentOwnReads op perm
  | .CommentCreate, perm => perm = POST_COMMENTS
  | .TagAdminister, perm => perm = ADMINISTER_CATEGORIES
  | .TagTermPermission, perm => tagTermReads op perm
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

/-- A comment step reads only its own operation's permission: a delete allowed by the any step read `delete any comment`, never `edit any comment`, and an update allowed by the own step read `edit own comments`, never `delete own comments`; a view reads neither. -/
theorem stepReads_comment_by_operation (itemType : String) :
    ¬ stepReads "delete" itemType .CommentAny EDIT_ANY_COMMENT
    ∧ ¬ stepReads "update" itemType .CommentAny DELETE_ANY_COMMENT
    ∧ ¬ stepReads "view" itemType .CommentAny EDIT_ANY_COMMENT
    ∧ ¬ stepReads "update" itemType .CommentOwn DELETE_OWN_COMMENTS
    ∧ ¬ stepReads "delete" itemType .CommentOwn EDIT_OWN_COMMENTS
    ∧ ¬ stepReads "view" itemType .CommentOwn EDIT_OWN_COMMENTS := by
  simp [stepReads, commentAnyReads, commentOwnReads, EDIT_ANY_COMMENT, DELETE_ANY_COMMENT,
    EDIT_OWN_COMMENTS, DELETE_OWN_COMMENTS]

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

theorem comment_write_reads (f : AccessFacts) (o a : String)
    (h : (comment_write f o a).allowed = true) :
    ((comment_write f o a).step = .CommentOwn ∧ has_permission f.viewer o = true)
    ∨ ((comment_write f o a).step = .CommentAdminister
        ∧ has_permission f.viewer ADMINISTER_COMMENTS = true)
    ∨ ((comment_write f o a).step = .CommentAny ∧ has_permission f.viewer a = true) := by
  unfold comment_write at h ⊢; repeat' split
  all_goals simp_all [AccessDecision.allow, AccessDecision.deny]

/-- When the comment rule allows, either the step read a site permission the
viewer holds, or it is one of the comment rule's three grants that read none:
a view, on an item the viewer may view, of a published comment or of their own
by its signed in author; or a plugin's grant of another operation, which no
plugin denies. -/
theorem step_comment_reads (f : AccessFacts) (h : (step_comment f).allowed = true) :
    (∃ perm, stepReads f.operation f.item.item_type (step_comment f).step perm
        ∧ has_permission f.viewer perm = true)
    ∨ ((step_comment f).step = .CommentPublished ∧ f.operation = "view"
        ∧ f.item.host_viewable = true ∧ f.item.published = true)
    ∨ ((step_comment f).step = .CommentOwn ∧ f.operation = "view"
        ∧ f.item.host_viewable = true ∧ viewer_is_author f.viewer f.item.author_id = true)
    ∨ ((step_comment f).step = .CommentPluginGrant ∧ f.operation ≠ "view"
        ∧ .Grant ∈ f.plugins ∧ .Deny ∉ f.plugins) := by
  unfold step_comment at h ⊢; split at h
  · simp [AccessDecision.deny] at h
  · rename_i hs; simp only [hs, Bool.false_eq_true, ite_false]
    split at h <;> rename_i hv
    · simp only [hv, ite_true]
      have hv' : f.operation = "view" := by simpa using hv
      unfold comment_view at h ⊢; repeat' split at h
      all_goals simp_all [AccessDecision.allow, AccessDecision.deny, stepReads]
    · simp only [hv, Bool.false_eq_true, ite_false]
      split at h <;> rename_i hd
      · simp [AccessDecision.deny] at h
      · simp only [hd, Bool.false_eq_true, ite_false]
        split at h <;> rename_i hg
        · simp only [hg, ite_true]
          exact Or.inr (Or.inr (Or.inr ⟨rfl, by simpa using hv, by simpa using hg, by simpa using hd⟩))
        · simp only [hg, Bool.false_eq_true, ite_false]
          left
          unfold comment_op at h ⊢; split at h <;> rename_i hop
          · unfold comment_create at h ⊢; split at h
            all_goals simp_all [AccessDecision.allow, AccessDecision.deny, stepReads]
          all_goals first
            | (simp [AccessDecision.deny] at h; done)
            | (rcases comment_write_reads f _ _ h with ⟨hst, hp⟩ | ⟨hst, hp⟩ | ⟨hst, hp⟩ <;>
                exact ⟨_, by simp only [hop, hst, stepReads, commentAnyReads, commentOwnReads], hp⟩)

/-- When the tag rule allows, either the step read a site permission the viewer
holds, or it is one of the tag rule's three grants that read none in the
model: the view of a published tag of a site wide category, the owner's
declared permission (read beside the facts, from the same narrowed
permissions), or the owner plugin's Grant. -/
theorem step_tag_reads (f : AccessFacts) (h : (step_tag f).allowed = true) :
    (∃ perm, stepReads f.operation f.item.item_type (step_tag f).step perm
        ∧ has_permission f.viewer perm = true)
    ∨ ((step_tag f).step = .TagSiteWide ∧ f.operation = "view" ∧ f.item.published = true
        ∧ f.item.tag_owned = false)
    ∨ ((step_tag f).step = .TagOwnerPermission ∧ f.item.owner_permission = true)
    ∨ ((step_tag f).step = .TagOwnerGrant ∧ .Grant ∈ f.plugins) := by
  unfold step_tag at h ⊢; split at h
  · simp [AccessDecision.deny] at h
  · rename_i hs; simp only [hs, Bool.false_eq_true, ite_false]
    split at h <;> rename_i hv
    · simp only [hv, ite_true]
      have hv' : f.operation = "view" := by simpa using hv
      unfold tag_view at h ⊢; repeat' split at h
      all_goals simp_all [AccessDecision.allow, AccessDecision.deny, stepReads]
    · simp only [hv, Bool.false_eq_true, ite_false]
      cases hop : term_permission f.operation with
      | none => simp [hop, AccessDecision.deny] at h
      | some t =>
        simp only [hop] at h ⊢
        by_cases ha : has_permission f.viewer ADMINISTER_CATEGORIES = true
        · simp only [ha, ite_true]
          exact Or.inl ⟨ADMINISTER_CATEGORIES, by simp [stepReads, AccessDecision.allow], ha⟩
        · have ha' : has_permission f.viewer ADMINISTER_CATEGORIES = false := by simpa using ha
          simp only [ha', Bool.false_eq_true, ite_false] at h ⊢
          unfold tag_write at h ⊢; repeat' split at h
          all_goals simp_all [AccessDecision.allow, AccessDecision.deny, stepReads, tagTermReads]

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

/-- When a principal is allowed an item, either the one administrator bypass applied, or a group role or a plugin granted it, or the media rule granted the signed in author their own media item or an item using it that the viewer may view, or the comment rule granted a view of a published comment, or of their own to its signed in author, on an item the viewer may view, or a plugin's grant of another operation on a comment, or the step that allowed read a site permission that the principal's roles grant within its token's scope and that `may` allows. -/
theorem access_allowed_only_by_roles_and_scope (p : Principal) (g : RoleGrants) (facts : AccessFacts)
    (allowed : (decide p g facts).allowed = true) :
    ((decide p g facts).step = .Bypass ∧ p.bypassesAccess = true)
    ∨ ((decide p g facts).step = .GroupAllow ∧ group_decision (facts.for_principal p g) = .Allow)
    ∨ ((decide p g facts).step = .PluginGrant
        ∧ (facts.for_principal p g).plugins.any (grant_reaches_item (facts.for_principal p g)) = true)
    ∨ ((decide p g facts).step = .MediaOwn ∧ facts.operation = "view"
        ∧ viewer_is_author (facts.for_principal p g).viewer facts.item.author_id = true)
    ∨ ((decide p g facts).step = .MediaUsedBy ∧ facts.item.used_by_viewable = true)
    ∨ ((decide p g facts).step = .CommentPublished ∧ facts.operation = "view"
        ∧ facts.item.host_viewable = true ∧ facts.item.published = true)
    ∨ ((decide p g facts).step = .CommentOwn ∧ facts.operation = "view"
        ∧ facts.item.host_viewable = true
        ∧ viewer_is_author (facts.for_principal p g).viewer facts.item.author_id = true)
    ∨ ((decide p g facts).step = .CommentPluginGrant ∧ facts.operation ≠ "view"
        ∧ .Grant ∈ facts.plugins ∧ .Deny ∉ facts.plugins)
    ∨ ((decide p g facts).step = .TagSiteWide ∧ facts.operation = "view"
        ∧ facts.item.published = true ∧ facts.item.tag_owned = false)
    ∨ ((decide p g facts).step = .TagOwnerPermission ∧ facts.item.owner_permission = true)
    ∨ ((decide p g facts).step = .TagOwnerGrant ∧ .Grant ∈ facts.plugins)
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
      ∨ ((decide_item_access f).step = .CommentPublished ∧ facts.operation = "view"
          ∧ facts.item.host_viewable = true ∧ facts.item.published = true)
      ∨ ((decide_item_access f).step = .CommentOwn ∧ facts.operation = "view"
          ∧ facts.item.host_viewable = true
          ∧ viewer_is_author f.viewer facts.item.author_id = true)
      ∨ ((decide_item_access f).step = .CommentPluginGrant ∧ facts.operation ≠ "view"
          ∧ .Grant ∈ facts.plugins ∧ .Deny ∉ facts.plugins)
      ∨ ((decide_item_access f).step = .TagSiteWide ∧ facts.operation = "view"
          ∧ facts.item.published = true ∧ facts.item.tag_owned = false)
      ∨ ((decide_item_access f).step = .TagOwnerPermission ∧ facts.item.owner_permission = true)
      ∨ ((decide_item_access f).step = .TagOwnerGrant ∧ .Grant ∈ facts.plugins)
      ∨ ∃ perm, stepReads facts.operation facts.item.item_type (decide_item_access f).step perm
          ∧ perm ∈ roleUnion p g ∧ p.inScope perm = true ∧ may p g perm = true :=
    fun perm hs hh =>
      .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr ⟨perm, hs, viewer_has hh⟩))))))))))
  rw [allowed_iff_step] at allowed
  rcases decide_cases f with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
  · rcases step_kind_some h with ⟨hdec, _⟩ | ⟨hdec, _⟩ | ⟨hdec, _⟩ | ⟨hdec, _⟩
    · rw [hdec] at allowed; cases allowed
    · have hm : (step_media f).allowed = true := by
        rw [step_media_allowing, ← hdec]; exact allowed
      rw [hdec]
      rcases step_media_reads f hm with ⟨perm, hs, hh⟩ | ⟨hs, hv, ha⟩ | ⟨hs, hu⟩
      · rw [← hdec] at hs ⊢; exact site perm hs hh
      · exact Or.inr (Or.inr (Or.inr (Or.inl ⟨hs, hv, ha⟩)))
      · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inl ⟨hs, hu⟩))))
    · have hm : (step_comment f).allowed = true := by
        rw [step_comment_allowing, ← hdec]; exact allowed
      rw [hdec]
      rcases step_comment_reads f hm with
        ⟨perm, hs, hh⟩ | ⟨hs, hv, hu, hp⟩ | ⟨hs, hv, hu, ha⟩ | ⟨hs, hv, hg, hn⟩
      · rw [← hdec] at hs ⊢; exact site perm hs hh
      · exact .inr (.inr (.inr (.inr (.inr (.inl ⟨hs, hv, hu, hp⟩)))))
      · exact .inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨hs, hv, hu, ha⟩))))))
      · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨hs, hv, hg, hn⟩)))))))
    · have hm : (step_tag f).allowed = true := by
        rw [step_tag_allowing, ← hdec]; exact allowed
      rw [hdec]
      rcases step_tag_reads f hm with ⟨perm, hs, hh⟩ | ⟨hs, hv, hp, ho⟩ | ⟨hs, ho⟩ | ⟨hs, hg⟩
      · rw [← hdec] at hs ⊢; exact site perm hs hh
      · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨hs, hv, hp, ho⟩))))))))
      · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨hs, ho⟩)))))))))
      · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨hs, hg⟩))))))))))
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
      exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr ⟨perm, by rw [hr]; exact hs, hv⟩))))))))))
    · have ho' : (ROLE_GRANTS.filter (fun gr => gr.own == true)).any (fun gr =>
          has_permission f.viewer (gr.permission f.operation f.item.item_type)) = true := by
        have e : (fun gr : RoleGrant => gr.own == true) = (fun gr => gr.own) := by
          funext gr; cases gr.own <;> rfl
        rw [e]; exact ho
      obtain ⟨perm, hs, hv⟩ := any_held ho'
      exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr ⟨perm, by rw [hr]; exact hs, hv⟩))))))))))
    · exact site VIEW_OWN_UNPUBLISHED (by rw [hr]; rfl) hv
    · rw [hr] at allowed; cases allowed

/-- The anonymous visitor, with or without a token, is allowed an item only through a site permission the site configured for the anonymous role (inside the token's scope), a group role's grant, a plugin's grant, the media rule's grant for an item using a media item, or the comment rule's grant of a published comment on an item they may view or a plugin's grant on a comment: it has no bypass and is nobody's author. -/
theorem anonymous_access_only_by_configured (t : Option (List Scope)) (g : RoleGrants)
    (facts : AccessFacts) (allowed : (decide ⟨.Anonymous, t⟩ g facts).allowed = true) :
    ((decide ⟨.Anonymous, t⟩ g facts).step = .GroupAllow)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .PluginGrant)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .MediaUsedBy)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .CommentPublished
        ∧ facts.item.host_viewable = true ∧ facts.item.published = true)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .CommentPluginGrant ∧ facts.operation ≠ "view")
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .TagSiteWide
        ∧ facts.item.published = true ∧ facts.item.tag_owned = false)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .TagOwnerPermission
        ∧ facts.item.owner_permission = true)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .TagOwnerGrant ∧ .Grant ∈ facts.plugins)
    ∨ ∃ perm, stepReads facts.operation facts.item.item_type (decide ⟨.Anonymous, t⟩ g facts).step perm
        ∧ perm ∈ grantsOf g ANONYMOUS_ROLE_ID := by
  rcases access_allowed_only_by_roles_and_scope _ g facts allowed with
    ⟨_, hb⟩ | ⟨hs, _⟩ | ⟨hs, _⟩ | ⟨_, _, ha⟩ | ⟨hs, _⟩ | ⟨hs, _, hh, hp⟩ | ⟨_, _, _, ha⟩
    | ⟨hs, hv, _⟩ | ⟨hs, _, hp, ho⟩ | ⟨hs, ho⟩ | ⟨hs, hg⟩ | ⟨perm, hs, hu, _⟩
  · simp [Principal.bypassesAccess, Principal.isAdmin, Principal.isAdminKind] at hb
  · exact Or.inl hs
  · exact Or.inr (Or.inl hs)
  · simp [AccessFacts.for_principal, viewer_of, viewer_is_author] at ha
  · exact Or.inr (Or.inr (Or.inl hs))
  · exact .inr (.inr (.inr (.inl ⟨hs, hh, hp⟩)))
  · simp [AccessFacts.for_principal, viewer_of, viewer_is_author] at ha
  · exact .inr (.inr (.inr (.inr (.inl ⟨hs, hv⟩))))
  · exact .inr (.inr (.inr (.inr (.inr (.inl ⟨hs, hp, ho⟩)))))
  · exact .inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨hs, ho⟩))))))
  · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨hs, hg⟩)))))))
  · refine .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr ⟨perm, hs, ?_⟩)))))))
    simpa [roleUnion, Principal.roles] using hu

end Trovato
