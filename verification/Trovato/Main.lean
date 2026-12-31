import Trovato.AccessTheorems
import Trovato.PermissionsTheorems
import Trovato.StagePublishReferences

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
viewer may view, or its plugin's grant, or the menu link rule's grant of a
view of an enabled link to who may follow it, or the translation rule's grants
to who may view, edit or delete the original, or the profile rule's grant to the
signed in person whose profile it is). The permission the menu link rule
reads is the one the link itself names, and the one the translation rule reads
itself is `translate content`.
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
  | .TileAdminister, perm => perm = ADMINISTER_SITE_TILES ∨ perm = ADMINISTER_SITE
  | .TranslationTranslate, perm => perm = TRANSLATE_CONTENT
  | .ProfileAdminister, perm => perm = ADMINISTER_USERS
  | .ProfileView, perm => perm = ACCESS_USER_PROFILES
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
/-- A grant of the translation rule that reads no site permission itself: the
viewer may view the original of a published translation, may edit the original, or
may delete it. The item check decided each. -/
def OriginalGrant (f : AccessFacts) (step : AccessStep) : Prop :=
  ∃ o, f.item.original = some o ∧
    ((step = .TranslationPublished ∧ f.operation = "view" ∧ f.item.published = true
        ∧ o.viewable = true)
    ∨ (step = .TranslationEdit ∧ (f.operation = "view" ∨ f.operation ∈ TRANSLATION_WRITES)
        ∧ o.editable = true)
    ∨ (step = .TranslationDelete ∧ f.operation = "delete" ∧ o.deletable = true))

/-- When the menu link rule allows, either the viewer holds the permission the
link names, or it is a view of an enabled link on Live they may follow. -/
theorem step_link_reads (f : AccessFacts) (h : (step_link f).allowed = true) :
    ((step_link f).step = .LinkAdminister ∧ ∃ perm, f.item.menu_permission = some perm
        ∧ has_permission f.viewer perm = true)
    ∨ ((step_link f).step = .LinkFollow ∧ f.operation = "view"
        ∧ f.item.published = true ∧ f.item.target_viewable = true
        ∧ f.stage.is_live = true) := by
  unfold step_link at h ⊢
  split at h
  · simp [AccessDecision.deny] at h
  · rename_i hs; simp only [hs, Bool.false_eq_true, ite_false]
    split at h
    · simp [AccessDecision.deny] at h
    · rename_i ho; simp only [ho, Bool.false_eq_true, ite_false]
      split at h
      · simp [AccessDecision.deny] at h
      · rename_i permission hp
        split at h
        · rename_i hh; simp only [hp, hh, ite_true]
          exact Or.inl ⟨rfl, permission, rfl, hh⟩
        · rename_i hh; simp only [hp, hh, Bool.false_eq_true, ite_false]
          split at h
          · rename_i hf; simp only [hf, ite_true]
            simp only [Bool.and_eq_true, beq_iff_eq] at hf
            exact Or.inr ⟨rfl, hf.1.1.1, hf.1.1.2, hf.1.2, hf.2⟩
          · simp [AccessDecision.deny] at h

/-- When the tile rule allows, the step read a site permission the viewer
holds: `administer site tiles` or `administer site`. -/
theorem step_tile_reads (f : AccessFacts) (h : (step_tile f).allowed = true) :
    ∃ perm, stepReads f.operation f.item.item_type (step_tile f).step perm
        ∧ has_permission f.viewer perm = true := by
  rcases step_tile_allowed h with h1 | h1
  · rcases step_tile_answers f with ht | ht
    · rw [ht]; exact ⟨_, Or.inl rfl, h1⟩
    · rw [ht] at h; simp [AccessDecision.deny] at h
  · rcases step_tile_answers f with ht | ht
    · rw [ht]; exact ⟨_, Or.inr rfl, h1⟩
    · rw [ht] at h; simp [AccessDecision.deny] at h
/-- When the translation rule allows, either it read `translate content`, which
the viewer holds, on content they may view, or it is one of its three grants that
read no permission of its own: what the viewer may do with the original. -/
theorem step_translation_reads (f : AccessFacts) (h : (step_translation f).allowed = true) :
    (∃ perm, stepReads f.operation f.item.item_type (step_translation f).step perm
        ∧ has_permission f.viewer perm = true)
    ∨ OriginalGrant f (step_translation f).step := by
  unfold step_translation at h ⊢
  split at h
  · simp [AccessDecision.deny] at h
  · rename_i hs; simp only [hs, Bool.false_eq_true, ite_false]
    split at h
    · simp [AccessDecision.deny] at h
    · rename_i o ho
      split at h
      · rename_i hp; simp only [ho, hp, ite_true]
        simp only [Bool.and_eq_true, beq_iff_eq] at hp
        exact Or.inr ⟨o, ho, Or.inl ⟨rfl, hp.1.1, hp.1.2, hp.2⟩⟩
      · rename_i hp; simp only [ho, hp, Bool.false_eq_true, ite_false]
        split at h
        · rename_i hw; simp only [hw, ite_true]
          unfold translation_write at h ⊢
          split at h
          · rename_i he; simp only [he, ite_true]
            refine Or.inr ⟨o, ho, Or.inr (Or.inl ⟨rfl, ?_, he⟩)⟩
            simpa using hw
          · rename_i he; simp only [he, Bool.false_eq_true, ite_false]
            split at h
            · rename_i ht; simp only [ht, ite_true]
              simp only [Bool.and_eq_true] at ht
              exact Or.inl ⟨TRANSLATE_CONTENT, rfl, ht.2⟩
            · simp [AccessDecision.deny] at h
        · rename_i hw; simp only [hw, Bool.false_eq_true, ite_false]
          split at h
          · rename_i hd; simp only [hd, ite_true]
            simp only [Bool.and_eq_true, beq_iff_eq] at hd
            exact Or.inr ⟨o, ho, Or.inr (Or.inr ⟨rfl, hd.1, hd.2⟩)⟩
          · simp [AccessDecision.deny] at h

/-- When the profile rule allows, either the step read a site permission the
viewer holds, `administer users` or `access user profiles`, or it is the rule's
one grant that reads none: the signed in person whose profile it is. -/
theorem step_profile_reads (f : AccessFacts) (h : (step_profile f).allowed = true) :
    (∃ perm, stepReads f.operation f.item.item_type (step_profile f).step perm
        ∧ has_permission f.viewer perm = true)
    ∨ ((step_profile f).step = .ProfileOwn
        ∧ viewer_is_author f.viewer f.item.author_id = true) := by
  unfold step_profile at h ⊢
  split at h
  · simp [AccessDecision.deny] at h
  · rename_i hs; simp only [hs, Bool.false_eq_true, ite_false]
    split at h
    · simp [AccessDecision.deny] at h
    · rename_i hop; simp only [hop, Bool.false_eq_true, ite_false]
      split at h
      · rename_i ho; simp only [ho, ite_true]; exact Or.inr ⟨rfl, trivial⟩
      · rename_i ho; simp only [ho, Bool.false_eq_true, ite_false]
        split at h
        · rename_i ha; simp only [ha, ite_true]
          exact Or.inl ⟨ADMINISTER_USERS, rfl, ha⟩
        · rename_i ha; simp only [ha, Bool.false_eq_true, ite_false]
          split at h
          · rename_i hg; simp only [hg, ite_true]
            simp only [Bool.and_eq_true] at hg
            exact Or.inl ⟨ACCESS_USER_PROFILES, rfl, hg.2⟩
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

/-- When a principal is allowed an item, either the one administrator bypass applied, or a group role or a plugin granted it, or the media rule granted the signed in author their own media item or an item using it that the viewer may view, or the comment rule granted a view of a published comment, or of their own to its signed in author, on an item the viewer may view, or a plugin's grant of another operation on a comment, or the tag rule granted a view of a published tag of a site wide category, a grant through the permission its category's owner declares or the owner plugin's grant, or the menu link rule granted the holder of the permission the link names, which the principal's roles grant within its token's scope, or a view of an enabled link to who may follow it, or the translation rule granted what the viewer may do with the original, or the profile rule granted the signed in person their own profile, or the step that allowed read a site permission that the principal's roles grant within its token's scope and that `may` allows. -/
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
    ∨ ((decide p g facts).step = .LinkAdminister ∧ ∃ perm, facts.item.menu_permission = some perm
        ∧ perm ∈ roleUnion p g ∧ p.inScope perm = true ∧ may p g perm = true)
    ∨ ((decide p g facts).step = .LinkFollow ∧ facts.operation = "view"
        ∧ facts.item.published = true ∧ facts.item.target_viewable = true
        ∧ facts.stage.is_live = true)
    ∨ OriginalGrant facts (decide p g facts).step
    ∨ ((decide p g facts).step = .ProfileOwn
        ∧ viewer_is_author (facts.for_principal p g).viewer facts.item.author_id = true)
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
      ∨ ((decide_item_access f).step = .LinkAdminister
          ∧ ∃ perm, facts.item.menu_permission = some perm
          ∧ perm ∈ roleUnion p g ∧ p.inScope perm = true ∧ may p g perm = true)
      ∨ ((decide_item_access f).step = .LinkFollow ∧ facts.operation = "view"
          ∧ facts.item.published = true ∧ facts.item.target_viewable = true
        ∧ facts.stage.is_live = true)
      ∨ OriginalGrant facts (decide_item_access f).step
      ∨ ((decide_item_access f).step = .ProfileOwn
          ∧ viewer_is_author f.viewer facts.item.author_id = true)
      ∨ ∃ perm, stepReads facts.operation facts.item.item_type (decide_item_access f).step perm
          ∧ perm ∈ roleUnion p g ∧ p.inScope perm = true ∧ may p g perm = true :=
    fun perm hs hh =>
      .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (
        ⟨perm, hs, viewer_has hh⟩)))))))))))))))
  rw [allowed_iff_step] at allowed
  rcases decide_cases f with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
  · rcases step_kind_some h with ⟨hdec, _⟩ | ⟨hdec, _⟩ | ⟨hdec, _⟩ | ⟨hdec, _⟩ | ⟨hdec, _⟩
      | ⟨hdec, _⟩ | ⟨hdec, _⟩ | ⟨hdec, _⟩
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
    · have hm : (step_link f).allowed = true := by
        rw [step_link_allowing, ← hdec]; exact allowed
      rw [hdec]
      rcases step_link_reads f hm with ⟨hs, perm, hp, hh⟩ | ⟨hs, hv, hp, ht⟩
      · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl
          ⟨hs, perm, hp, viewer_has hh⟩)))))))))))
      · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl
          ⟨hs, hv, hp, ht⟩))))))))))))
    · have ht : (step_tile f).allowed = true := by
        rw [step_tile_allowing, ← hdec]; exact allowed
      rw [hdec]
      obtain ⟨perm, hs, hh⟩ := step_tile_reads f ht
      rw [← hdec] at hs ⊢; exact site perm hs hh
    · have hm : (step_translation f).allowed = true := by
        rw [step_translation_allowing, ← hdec]; exact allowed
      rw [hdec]
      rcases step_translation_reads f hm with ⟨perm, hs, hh⟩ | ho
      · rw [← hdec] at hs ⊢; exact site perm hs hh
      · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ho)))))))))))))
    · have hm : (step_profile f).allowed = true := by
        rw [step_profile_allowing, ← hdec]; exact allowed
      rw [hdec]
      rcases step_profile_reads f hm with ⟨perm, hs, hh⟩ | ho
      · rw [← hdec] at hs ⊢; exact site perm hs hh
      · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ho))))))))))))))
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
      exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (
        ⟨perm, by rw [hr]; exact hs, hv⟩)))))))))))))))
    · have ho' : (ROLE_GRANTS.filter (fun gr => gr.own == true)).any (fun gr =>
          has_permission f.viewer (gr.permission f.operation f.item.item_type)) = true := by
        have e : (fun gr : RoleGrant => gr.own == true) = (fun gr => gr.own) := by
          funext gr; cases gr.own <;> rfl
        rw [e]; exact ho
      obtain ⟨perm, hs, hv⟩ := any_held ho'
      exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (
        ⟨perm, by rw [hr]; exact hs, hv⟩)))))))))))))))
    · exact site VIEW_OWN_UNPUBLISHED (by rw [hr]; rfl) hv
    · rw [hr] at allowed; cases allowed

/-- The anonymous visitor, with or without a token, is allowed an item only through a site permission the site configured for the anonymous role (inside the token's scope), a group role's grant, a plugin's grant, the media rule's grant for an item using a media item, or the comment rule's grant of a published comment on an item they may view or a plugin's grant on a comment, the tag rule's grant of a published tag of a site wide category, through the owner's declared permission or the owner plugin's grant, or the menu link rule's grant of an enabled link they may follow or, when the anonymous role holds the permission the link names, of any, or the translation rule's grants to who may view, edit or delete the original: it has no bypass and is nobody's author. -/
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
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .LinkAdminister
        ∧ ∃ perm, facts.item.menu_permission = some perm ∧ perm ∈ grantsOf g ANONYMOUS_ROLE_ID)
    ∨ ((decide ⟨.Anonymous, t⟩ g facts).step = .LinkFollow
        ∧ facts.item.published = true ∧ facts.item.target_viewable = true
        ∧ facts.stage.is_live = true)
    ∨ OriginalGrant facts (decide ⟨.Anonymous, t⟩ g facts).step
    ∨ ∃ perm, stepReads facts.operation facts.item.item_type (decide ⟨.Anonymous, t⟩ g facts).step perm
        ∧ perm ∈ grantsOf g ANONYMOUS_ROLE_ID := by
  rcases access_allowed_only_by_roles_and_scope _ g facts allowed with
    ⟨_, hb⟩ | ⟨hs, _⟩ | ⟨hs, _⟩ | ⟨_, _, ha⟩ | ⟨hs, _⟩ | ⟨hs, _, hh, hp⟩ | ⟨_, _, _, ha⟩
    | ⟨hs, hv, _⟩ | ⟨hs, _, hp, ho⟩ | ⟨hs, ho⟩ | ⟨hs, hg⟩ | ⟨hs, perm, hp, hu, _⟩ | ⟨hs, _, hp, ht⟩
    | ho
    | ⟨_, ha⟩
    | ⟨perm, hs, hu, _⟩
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
  · refine .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨hs, perm, hp, ?_⟩))))))))
    simpa [roleUnion, Principal.roles] using hu
  · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ⟨hs, hp, ht⟩)))))))))
  · exact .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inl ho))))))))))
  · simp [AccessFacts.for_principal, viewer_of, viewer_is_author] at ha
  · refine .inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (.inr (⟨perm, hs, ?_⟩)))))))))))
    simpa [roleUnion, Principal.roles] using hu

/-! ## Publishing a stage and access

A publish writes rows; whether a viewer sees an item is the access decision's
alone, on the stage and the revision the item then has. -/

/-- What access reads of the items of a site besides the stage each is on: the
facts of an item at a revision (`published`, its author, its groups, the
plugins' verdicts), what is known of a stage, the item a comment is on, and the
items that use a media item. A publish writes none of these. -/
structure Site where
  facts : StagePublish.Uuid → Option StagePublish.Uuid → AccessFacts
  stage : StagePublish.Uuid → StageFacts
  host : StagePublish.Uuid → Option StagePublish.Uuid
  users : StagePublish.Uuid → List StagePublish.Uuid

/-- The facts of a view of item `x`, whose row is `row`: `see` says which other
items the viewer sees. -/
def viewFacts (w : Site) (see : StagePublish.Uuid → Bool) (x : StagePublish.Uuid)
    (row : StagePublish.ItemRow) : AccessFacts :=
  let f := w.facts x row.revision
  { f with
    operation := "view"
    stage := w.stage row.stage
    item := { f.item with
      host_viewable := ((w.host x).map see).getD false
      used_by_viewable := (w.users x).any see } }

/-- Whether the principal sees item `x` in `db`: the row is there and
`Access.decide` allows the view on the row's stage. A comment is seen through
the item it is on and a media item through an item that uses it, `depth` such
steps deep. -/
def visible (w : Site) (p : Principal) (g : RoleGrants) (db : StagePublish.Db) :
    Nat → StagePublish.Uuid → Bool
  | 0, _ => false
  | depth + 1, x => match db.item x with
    | none => false
    | some row => (Access.decide p g (viewFacts w (visible w p g db depth) x row)).allowed

/-- `y` is `x`, or an item `x` may be seen through: the item a comment is on, or
an item that uses a media item. -/
inductive SeenThrough (w : Site) : StagePublish.Uuid → StagePublish.Uuid → Prop
  | self (x) : SeenThrough w x x
  | host (x h y) : w.host x = some h → SeenThrough w h y → SeenThrough w x y
  | user (x u y) : u ∈ w.users x → SeenThrough w u y → SeenThrough w x y

theorem media_view_allowed (f : AccessFacts) : (media_view f).allowed =
    ((has_permission f.viewer ADMINISTER_MEDIA || has_permission f.viewer ACCESS_MEDIA_OVERVIEW
      || has_permission f.viewer EDIT_ANY_MEDIA || viewer_is_author f.viewer f.item.author_id)
      || f.item.used_by_viewable) := by
  unfold media_view
  repeat' split
  all_goals simp_all [AccessDecision.allow, AccessDecision.deny]

theorem comment_view_allowed (f : AccessFacts) : (comment_view f).allowed =
    (f.item.host_viewable && (f.item.published || viewer_is_author f.viewer f.item.author_id
      || has_permission f.viewer ADMINISTER_COMMENTS)) := by
  unfold comment_view
  repeat' split
  all_goals simp_all [AccessDecision.allow, AccessDecision.deny]

/-- Seeing more of the items an item is seen through never hides it. -/
theorem decide_item_access_mono (f : AccessFacts) (host used host' used' : Bool)
    (hh : host = true → host' = true) (hu : used = true → used' = true)
    (h : (decide_item_access { f with item := { f.item with
      host_viewable := host, used_by_viewable := used } }).allowed = true) :
    (decide_item_access { f with item := { f.item with
      host_viewable := host', used_by_viewable := used' } }).allowed = true := by
  have media : (step_media { f with item := { f.item with
        host_viewable := host, used_by_viewable := used } }).allowed = true →
      (step_media { f with item := { f.item with
        host_viewable := host', used_by_viewable := used' } }).allowed = true := by
    clear h
    intro h
    unfold step_media at h ⊢
    split at h
    · cases h
    · rename_i hc
      rw [ite_eq_right hc]
      unfold media_op at h ⊢
      dsimp only at h ⊢
      split at h
      · rw [media_view_allowed] at h ⊢
        dsimp only at h ⊢
        simp only [Bool.or_eq_true] at h ⊢
        exact h.imp_right hu
      all_goals exact h
  have comment : (step_comment { f with item := { f.item with
        host_viewable := host, used_by_viewable := used } }).allowed = true →
      (step_comment { f with item := { f.item with
        host_viewable := host', used_by_viewable := used' } }).allowed = true := by
    clear h
    intro h
    unfold step_comment at h ⊢
    split at h
    · cases h
    · rename_i hc
      rw [ite_eq_right hc]
      split at h
      · rename_i hv
        rw [ite_eq_left hv]
        rw [comment_view_allowed] at h ⊢
        dsimp only at h ⊢
        simp only [Bool.and_eq_true] at h ⊢
        exact ⟨hh h.1, h.2⟩
      · rename_i hv
        rw [ite_eq_right hv]; exact h
  unfold decide_item_access at h ⊢
  cases hb : step_bypass f with
  | some d =>
    have e : ∀ a b, step_bypass { f with item := { f.item with
      host_viewable := a, used_by_viewable := b } } = some d := fun _ _ => hb
    rw [e] at h ⊢; exact h
  | none =>
    have e : ∀ a b, step_bypass { f with item := { f.item with
      host_viewable := a, used_by_viewable := b } } = none := fun _ _ => hb
    rw [e] at h ⊢
    unfold step_kind at h ⊢
    by_cases h0 : f.item.kind = CONTENT_CODE
    · simp only [h0, ite_true] at h ⊢; exact h
    · by_cases h1 : f.item.kind = MEDIA_CODE
      · simp only [h0, h1, ite_false, ite_true] at h ⊢
        exact media h
      · by_cases h2 : f.item.kind = COMMENT_CODE
        · simp only [h0, h1, h2, ite_false, ite_true] at h ⊢
          exact comment h
        · simp only [h0, h1, h2, ite_false] at h ⊢; exact h

/-- After a publish, a viewer sees an item only if the item is there and the access decision allows the view on the stage it is now on, at the revision it now has. -/
theorem after_a_publish_access_still_decides (w : Site) (p : Principal) (g : RoleGrants)
    (db : StagePublish.Db) (s : StagePublish.PublishSnapshot)
    (r : StagePublish.ConflictResolution) (depth : Nat) (x : StagePublish.Uuid)
    (h : visible w p g (StagePublish.apply s.stage_id db (StagePublish.plan_publish s r).steps)
      (depth + 1) x = true) :
    ∃ row, (StagePublish.apply s.stage_id db (StagePublish.plan_publish s r).steps).item x = some row
      ∧ (Access.decide p g (viewFacts w (visible w p g
          (StagePublish.apply s.stage_id db (StagePublish.plan_publish s r).steps) depth) x row)).allowed
          = true
      ∧ (viewFacts w (visible w p g
          (StagePublish.apply s.stage_id db (StagePublish.plan_publish s r).steps) depth) x row).stage
          = w.stage row.stage := by
  unfold visible at h
  split at h
  · cases h
  · rename_i row hrow; exact ⟨row, hrow, h, rfl⟩

/-- A publish makes an item visible to someone who did not see it only by moving to Live, or publishing the revision of, that item or one it is seen through, and only one the stage held and the resolution did not skip. -/
theorem a_publish_shows_only_what_it_publishes (w : Site) (p : Principal) (g : RoleGrants)
    (db : StagePublish.Db) (s : StagePublish.PublishSnapshot)
    (r : StagePublish.ConflictResolution) (depth : Nat) (x : StagePublish.Uuid)
    (before : visible w p g db depth x = false)
    (after : visible w p g (StagePublish.apply s.stage_id db (StagePublish.plan_publish s r).steps)
      depth x = true) :
    ∃ y, SeenThrough w x y ∧ ¬ StagePublish.Skipped s r (StagePublish.rowKey StagePublish.ITEM y)
      ∧ ((.MoveItem y ∈ (StagePublish.plan_publish s r).steps ∧ ∃ i ∈ s.items, i.id = y)
        ∨ ∃ q ∈ s.revisions, q.item = y
          ∧ .PublishRevision y q.revision ∈ (StagePublish.plan_publish s r).steps) := by
  induction depth generalizing x with
  | zero => cases after
  | succ depth ih =>
    by_cases hm : .MoveItem x ∈ (StagePublish.plan_publish s r).steps
    · have hi := StagePublish.mem_moved_items.mp (StagePublish.moveItem_mem hm)
      exact ⟨x, .self x, fun hk => hi.2 (StagePublish.mem_unwritten.mpr hk), .inl ⟨hm, hi.1⟩⟩
    · by_cases hv : ∃ v, .PublishRevision x v ∈ (StagePublish.plan_publish s r).steps
      · obtain ⟨v, hv⟩ := hv
        obtain ⟨q, hq, rfl, rfl⟩ := StagePublish.revision_mem hv
        have hi := StagePublish.mem_published_revisions.mp hq
        exact ⟨q.item, .self _, fun hk => hi.2.1 (StagePublish.mem_unwritten.mpr hk),
          .inr ⟨q, hi.1, rfl, hv⟩⟩
      · -- the row is as it was: something it is seen through came into view
        unfold visible at before after
        split at after
        · cases after
        · rename_i row hrow
          have hdb := StagePublish.item_untouched _ _ _ _ _ hm (fun v e => hv ⟨v, e⟩) hrow
          rw [hdb] at before
          simp only at before
          apply Classical.byContradiction
          intro hno
          have through : ∀ y, (w.host x = some y ∨ y ∈ w.users x) →
              visible w p g (StagePublish.apply s.stage_id db
                (StagePublish.plan_publish s r).steps) depth y = true →
              visible w p g db depth y = true := by
            intro y hy hv'
            cases hb : visible w p g db depth y with
            | true => rfl
            | false =>
              obtain ⟨z, hz, hrest⟩ := ih y hb hv'
              refine absurd ⟨z, ?_, hrest⟩ hno
              rcases hy with hy | hy
              · exact .host x y z hy hz
              · exact .user x y z hy hz
          have := decide_item_access_mono
            ((viewFacts w (visible w p g db depth) x row).for_principal p g)
            _ _
            (((w.host x).map (visible w p g db depth)).getD false)
            ((w.users x).any (visible w p g db depth)) ?_ ?_ after
          · unfold Access.decide at before
            exact absurd this (by rw [Bool.not_eq_true]; exact before)
          · intro h
            cases hh : w.host x with
            | none => rw [hh] at h; cases h
            | some y => rw [hh] at h; exact through y (.inl hh) h
          · intro h
            obtain ⟨y, hy, h⟩ := List.any_eq_true.mp h
            exact List.any_eq_true.mpr ⟨y, hy, through y (.inr hy) h⟩

/-- An item that a publish leaves on an Internal stage, by a skip or because it is another stage's, stays hidden from the anonymous visitor. -/
theorem a_publish_never_shows_staged_work_to_anonymous (w : Site) (p : Principal) (g : RoleGrants)
    (db : StagePublish.Db) (s : StagePublish.PublishSnapshot)
    (r : StagePublish.ConflictResolution) (depth : Nat) (x : StagePublish.Uuid)
    (row : StagePublish.ItemRow) (hrow : db.item x = some row) (name : String)
    (internal : w.stage row.stage = .Found name .Internal) (anon : p.kind = .Anonymous)
    (hm : .MoveItem x ∉ (StagePublish.plan_publish s r).steps) :
    visible w p g (StagePublish.apply s.stage_id db (StagePublish.plan_publish s r).steps)
      depth x = false := by
  cases depth with
  | zero => rfl
  | succ depth =>
    unfold visible
    split
    · rfl
    · rename_i now hnow
      have h1 : ((StagePublish.apply s.stage_id db (StagePublish.plan_publish s r).steps).item x).map
          (·.stage) = some now.stage := by rw [hnow]; rfl
      rw [StagePublish.item_stage, hrow] at h1
      have hs : now.stage = row.stage := by
        rcases (StagePublish.eff_after h1).2 with ⟨h, _⟩ | ⟨_, h, _⟩
        · simpa using h.symm
        · exact absurd h hm
      unfold Access.decide
      rw [anonymous_never_on_internal_stage]
      · rfl
      · simp [anonymous, AccessFacts.for_principal, viewer_of, anon, Principal.bypassesAccess,
          Principal.isAdmin, Principal.isAdminKind, Principal.isBackground]
      · simp [AccessFacts.for_principal, viewFacts, hs, internal, stage_is_internal]

end Trovato
