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
    | none => match step_kind f with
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
  cases step_bypass f <;> cases step_kind f <;> cases step_stage f <;> cases step_groups f <;>
    cases step_published f <;> cases step_plugins f <;> rfl

theorem step_bypass_some {f d} (h : step_bypass f = some d) :
    d = allow .Bypass ∧ f.viewer.admin = true := by
  unfold step_bypass at h; split at h <;> simp_all

theorem step_bypass_none {f} : step_bypass f = none ↔ f.viewer.admin = false := by
  unfold step_bypass; split <;> rename_i h <;> cases ha : f.viewer.admin <;> simp_all

/-- The Kind step decides a media item by the media rule, a comment by the
comment rule, a tag by the tag rule, a menu link by the menu link rule, a tile
by the tile rule, a
translation by the translation rule, a profile by the profile rule, and every other kind but content by its
deny. -/
theorem step_kind_some {f d} (h : step_kind f = some d) :
    (d = deny .KindDeny ∧ f.item.kind ≠ CONTENT_CODE ∧ f.item.kind ≠ MEDIA_CODE
      ∧ f.item.kind ≠ COMMENT_CODE ∧ f.item.kind ≠ TAG_CODE ∧ f.item.kind ≠ MENU_LINK_CODE
      ∧ f.item.kind ≠ TILE_CODE
      ∧ f.item.kind ≠ TRANSLATION_CODE ∧ f.item.kind ≠ PROFILE_CODE)
    ∨ (d = step_media f ∧ f.item.kind = MEDIA_CODE)
    ∨ (d = step_comment f ∧ f.item.kind = COMMENT_CODE)
    ∨ (d = step_tag f ∧ f.item.kind = TAG_CODE)
    ∨ (d = step_link f ∧ f.item.kind = MENU_LINK_CODE)
    ∨ (d = step_tile f ∧ f.item.kind = TILE_CODE)
    ∨ (d = step_translation f ∧ f.item.kind = TRANSLATION_CODE)
    ∨ (d = step_profile f ∧ f.item.kind = PROFILE_CODE) := by
  unfold step_kind at h
  split at h
  · cases h
  · split at h
    · simp_all
    · split at h
      · simp_all
      · split at h
        · simp_all
        · split at h
          · simp_all
          · split at h
            · simp_all
            · split at h
              · simp_all
              · split at h <;> simp_all

theorem step_kind_none {f} : step_kind f = none ↔ f.item.kind = CONTENT_CODE := by
  unfold step_kind; split
  · simp_all
  · split
    · simp_all
    · split
      · simp_all
      · split
        · simp_all
        · split
          · simp_all
          · split
            · simp_all
            · split
              · simp_all
              · split <;> simp_all

theorem step_kind_media {f} (h : f.item.kind = MEDIA_CODE) : step_kind f = some (step_media f) := by
  unfold step_kind; simp [h, MEDIA_CODE, CONTENT_CODE]

theorem step_kind_comment {f} (h : f.item.kind = COMMENT_CODE) :
    step_kind f = some (step_comment f) := by
  unfold step_kind; simp [h, COMMENT_CODE, MEDIA_CODE, CONTENT_CODE]

theorem step_kind_tag {f} (h : f.item.kind = TAG_CODE) : step_kind f = some (step_tag f) := by
  unfold step_kind; simp [h, TAG_CODE, COMMENT_CODE, MEDIA_CODE, CONTENT_CODE]

theorem step_kind_link {f} (h : f.item.kind = MENU_LINK_CODE) :
    step_kind f = some (step_link f) := by
  unfold step_kind; simp [h, MENU_LINK_CODE, TAG_CODE, COMMENT_CODE, MEDIA_CODE, CONTENT_CODE]

theorem step_kind_tile {f} (h : f.item.kind = TILE_CODE) :
    step_kind f = some (step_tile f) := by
  unfold step_kind; simp [h, TILE_CODE, MENU_LINK_CODE, TAG_CODE, COMMENT_CODE, MEDIA_CODE, CONTENT_CODE]

theorem step_kind_translation {f} (h : f.item.kind = TRANSLATION_CODE) :
    step_kind f = some (step_translation f) := by
  unfold step_kind
  simp [h, TRANSLATION_CODE, TILE_CODE, MENU_LINK_CODE, TAG_CODE, COMMENT_CODE, MEDIA_CODE,
    CONTENT_CODE]

theorem step_kind_profile {f} (h : f.item.kind = PROFILE_CODE) :
    step_kind f = some (step_profile f) := by
  unfold step_kind
  simp [h, PROFILE_CODE, TRANSLATION_CODE, TILE_CODE, MENU_LINK_CODE, TAG_CODE, COMMENT_CODE,
    MEDIA_CODE, CONTENT_CODE]

theorem step_kind_other {f} (hc : f.item.kind ≠ CONTENT_CODE) (hm : f.item.kind ≠ MEDIA_CODE)
    (hn : f.item.kind ≠ COMMENT_CODE) (hg : f.item.kind ≠ TAG_CODE)
    (hl : f.item.kind ≠ MENU_LINK_CODE) (ht : f.item.kind ≠ TILE_CODE)
    (hr : f.item.kind ≠ TRANSLATION_CODE) (hp : f.item.kind ≠ PROFILE_CODE) :
    step_kind f = some (deny .KindDeny) := by
  unfold step_kind; simp [hc, hm, hn, hg, hl, ht, hr, hp]

/-- What the tile rule needs to allow anything: the facts name the permission
that opens the site's tile screens here, `administer site tiles` or
`administer site`, and the viewer holds it. -/
theorem step_tile_allowed_here {f : AccessFacts} (h : (step_tile f).allowed = true) :
    ∃ p, f.item.tile_permission = some p
      ∧ (p = ADMINISTER_SITE_TILES ∨ p = ADMINISTER_SITE)
      ∧ has_permission f.viewer p = true := by
  unfold step_tile at h
  split at h
  · simp [deny] at h
  · split at h
    · rename_i hg
      have hman := (Bool.and_eq_true_iff.mp hg).2
      unfold manages_tiles at hman
      cases hp : f.item.tile_permission with
      | none => simp [hp] at hman
      | some p =>
        simp only [hp, Bool.and_eq_true, Bool.or_eq_true, beq_iff_eq] at hman
        exact ⟨p, rfl, hman.1, hman.2⟩
    · simp [deny] at h

/-- What the tile rule needs to allow anything, whatever the host:
`administer site tiles` or `administer site`. -/
theorem step_tile_allowed {f : AccessFacts} (h : (step_tile f).allowed = true) :
    has_permission f.viewer ADMINISTER_SITE_TILES = true
    ∨ has_permission f.viewer ADMINISTER_SITE = true := by
  obtain ⟨p, _, hp, hh⟩ := step_tile_allowed_here h
  rcases hp with rfl | rfl
  · exact Or.inl hh
  · exact Or.inr hh

/-- The two answers of the tile rule. -/
theorem step_tile_answers (f : AccessFacts) :
    step_tile f = allow .TileAdminister ∨ step_tile f = deny .TileDeny := by
  unfold step_tile; repeat' split
  all_goals simp

/-- The steps the media rule answers with. -/
def media_step : AccessStep → Bool
  | .MediaAdminister | .MediaAny | .MediaOwn | .MediaUsedBy | .MediaCreate | .MediaDeny => true
  | _ => false

/-- The six answers of the media rule. -/
def media_answers : List AccessDecision :=
  [allow .MediaAdminister, allow .MediaAny, allow .MediaOwn, allow .MediaUsedBy,
   allow .MediaCreate, deny .MediaDeny]

theorem media_write_answers (f : AccessFacts) (a o : String) :
    media_write f a o ∈ media_answers := by
  unfold media_write; repeat' split
  all_goals simp [media_answers]

theorem step_media_answers (f : AccessFacts) : step_media f ∈ media_answers := by
  unfold step_media; split
  · simp [media_answers]
  · unfold media_op; split
    · unfold media_view; repeat' split
      all_goals simp [media_answers]
    · unfold media_create; repeat' split
      all_goals simp [media_answers]
    all_goals first | exact media_write_answers f _ _ | simp [media_answers]

/-- The media rule answers with a media step, and allows exactly when that
step is not its deny. -/
theorem step_media_step (f : AccessFacts) :
    media_step (step_media f).step = true
    ∧ ((step_media f).allowed = true ↔ (step_media f).step ≠ .MediaDeny) := by
  have h := step_media_answers f
  simp only [media_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h | h | h <;> rw [h] <;> simp [allow, deny, media_step]

/-- What the media rule needs to allow a view: `administer media`, `access
media overview` or `edit any media`, or the signed in author, or an item
using it that the viewer may view. -/
theorem step_media_view_allowed {f : AccessFacts} (view : f.operation = "view")
    (h : (step_media f).allowed = true) :
    has_permission f.viewer ADMINISTER_MEDIA = true
    ∨ has_permission f.viewer ACCESS_MEDIA_OVERVIEW = true
    ∨ has_permission f.viewer EDIT_ANY_MEDIA = true
    ∨ viewer_is_author f.viewer f.item.author_id = true
    ∨ f.item.used_by_viewable = true := by
  unfold step_media at h; split at h
  · simp [deny] at h
  · unfold media_op at h; rw [view] at h; simp only at h
    unfold media_view at h
    repeat' split at h
    all_goals simp_all [allow, deny]

/-- Every grant through which the media rule allows anything. -/
theorem step_media_allowed (f : AccessFacts) (h : (step_media f).allowed = true) :
    has_permission f.viewer ADMINISTER_MEDIA = true
    ∨ has_permission f.viewer ACCESS_MEDIA_OVERVIEW = true
    ∨ has_permission f.viewer EDIT_ANY_MEDIA = true
    ∨ has_permission f.viewer DELETE_ANY_MEDIA = true
    ∨ has_permission f.viewer CREATE_MEDIA = true
    ∨ viewer_is_author f.viewer f.item.author_id = true
    ∨ f.item.used_by_viewable = true := by
  unfold step_media at h; split at h
  · simp [deny] at h
  · unfold media_op at h; split at h
    · unfold media_view at h; repeat' split at h
      all_goals simp_all [allow, deny]
    · unfold media_create at h; repeat' split at h
      all_goals simp_all [allow, deny]
    all_goals (try unfold media_write at h); (try repeat' split at h)
    all_goals simp_all [allow, deny]

/-- The steps the comment rule answers with. -/
def comment_step : AccessStep → Bool
  | .CommentPublished | .CommentOwn | .CommentAdminister | .CommentAny | .CommentCreate
  | .CommentPluginGrant | .CommentPluginDeny | .CommentDeny => true
  | _ => false

/-- The eight answers of the comment rule. -/
def comment_answers : List AccessDecision :=
  [allow .CommentPublished, allow .CommentOwn, allow .CommentAdminister, allow .CommentAny,
   allow .CommentCreate, allow .CommentPluginGrant, deny .CommentPluginDeny, deny .CommentDeny]

theorem comment_write_answers (f : AccessFacts) (o a : String) :
    comment_write f o a ∈ comment_answers := by
  unfold comment_write; repeat' split
  all_goals simp [comment_answers]

theorem comment_op_answers (f : AccessFacts) : comment_op f ∈ comment_answers := by
  unfold comment_op; split
  · unfold comment_create; split <;> simp [comment_answers]
  all_goals first | exact comment_write_answers f _ _ | simp [comment_answers]

theorem step_comment_answers (f : AccessFacts) : step_comment f ∈ comment_answers := by
  unfold step_comment comment_view; repeat' split
  all_goals first | exact comment_op_answers f | simp [comment_answers]

/-- The comment rule answers with a comment step, and allows exactly when that
step is neither of its two denies. -/
theorem step_comment_step (f : AccessFacts) :
    comment_step (step_comment f).step = true
    ∧ ((step_comment f).allowed = true ↔
      (step_comment f).step ≠ .CommentDeny ∧ (step_comment f).step ≠ .CommentPluginDeny) := by
  have h := step_comment_answers f
  simp only [comment_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h | h | h | h | h <;> rw [h] <;> simp [allow, deny, comment_step]

/-- What opens a comment to a view: the item it is on is visible to the
viewer, and the comment is published, or the viewer is its signed in author or
holds `administer comments`. -/
def comment_view_open (f : AccessFacts) : Prop :=
  f.item.host_viewable = true
  ∧ (f.item.published = true
    ∨ viewer_is_author f.viewer f.item.author_id = true
    ∨ has_permission f.viewer ADMINISTER_COMMENTS = true)

/-- What opens a comment to any other operation: no plugin denies, and a
plugin grants, or the viewer holds one of the comment permissions (an own one
only as its signed in author). -/
def comment_write_open (f : AccessFacts) : Prop :=
  .Deny ∉ f.plugins
  ∧ (.Grant ∈ f.plugins
    ∨ has_permission f.viewer ADMINISTER_COMMENTS = true
    ∨ has_permission f.viewer EDIT_ANY_COMMENT = true
    ∨ has_permission f.viewer DELETE_ANY_COMMENT = true
    ∨ has_permission f.viewer POST_COMMENTS = true
    ∨ (viewer_is_author f.viewer f.item.author_id = true
      ∧ (has_permission f.viewer EDIT_OWN_COMMENTS = true
        ∨ has_permission f.viewer DELETE_OWN_COMMENTS = true)))

/-- What the comment rule needs to allow a view. -/
theorem step_comment_view_allowed {f : AccessFacts} (view : f.operation = "view")
    (h : (step_comment f).allowed = true) : comment_view_open f := by
  unfold step_comment at h; split at h
  · simp [deny] at h
  · simp only [view, beq_self_eq_true, ite_true] at h
    unfold comment_view at h; unfold comment_view_open
    repeat' split at h
    all_goals simp_all [allow, deny]

/-- What the comment rule needs to allow any operation but view. -/
theorem step_comment_write_allowed {f : AccessFacts} (not_view : f.operation ≠ "view")
    (h : (step_comment f).allowed = true) : comment_write_open f := by
  unfold step_comment at h; split at h
  · simp [deny] at h
  · have hv : (f.operation == "view") = false := by simpa using not_view
    simp only [hv, Bool.false_eq_true, ite_false] at h
    unfold comment_write_open
    split at h
    · simp [deny] at h
    · rename_i hd
      refine ⟨by simpa using hd, ?_⟩
      split at h
      · rename_i hg; exact Or.inl (by simpa using hg)
      · unfold comment_op at h; split at h
        · unfold comment_create at h; split at h <;> simp_all [allow, deny]
        all_goals (try unfold comment_write at h); (try repeat' split at h)
        all_goals simp_all [allow, deny]

/-- Every grant through which the comment rule allows anything. -/
theorem step_comment_allowed (f : AccessFacts) (h : (step_comment f).allowed = true) :
    (f.operation = "view" ∧ comment_view_open f)
    ∨ (f.operation ≠ "view" ∧ comment_write_open f) := by
  by_cases hv : f.operation = "view"
  · exact Or.inl ⟨hv, step_comment_view_allowed hv h⟩
  · exact Or.inr ⟨hv, step_comment_write_allowed hv h⟩

/-- The steps the tag rule answers with. -/
def tag_step : AccessStep → Bool
  | .TagSiteWide | .TagAdminister | .TagTermPermission | .TagOwnerPermission
  | .TagOwnerGrant | .TagOwnerDeny | .TagDeny => true
  | _ => false

/-- The seven answers of the tag rule. -/
def tag_answers : List AccessDecision :=
  [allow .TagSiteWide, allow .TagAdminister, allow .TagTermPermission,
   allow .TagOwnerPermission, allow .TagOwnerGrant, deny .TagOwnerDeny, deny .TagDeny]

theorem tag_view_answers (f : AccessFacts) : tag_view f ∈ tag_answers := by
  unfold tag_view; repeat' split
  all_goals simp [tag_answers]

theorem tag_write_answers (f : AccessFacts) (t : String) : tag_write f t ∈ tag_answers := by
  unfold tag_write; repeat' split
  all_goals simp [tag_answers]

theorem step_tag_answers (f : AccessFacts) : step_tag f ∈ tag_answers := by
  unfold step_tag; repeat' split
  all_goals first | exact tag_view_answers f | exact tag_write_answers f _ | simp [tag_answers]

/-- The tag rule answers with a tag step, and allows exactly when that step is
neither of its two denies. -/
theorem step_tag_step (f : AccessFacts) :
    tag_step (step_tag f).step = true
    ∧ ((step_tag f).allowed = true ↔
      (step_tag f).step ≠ .TagDeny ∧ (step_tag f).step ≠ .TagOwnerDeny) := by
  have h := step_tag_answers f
  simp only [tag_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h | h | h | h <;> rw [h] <;> simp [allow, deny, tag_step]

/-- What opens a tag to a view: the viewer holds `administer categories`; or
the tag is published, and its category is site wide, or the viewer holds the
owner's declared permission, or the owner's plugin grants it. -/
def tag_view_open (f : AccessFacts) : Prop :=
  has_permission f.viewer ADMINISTER_CATEGORIES = true
  ∨ (f.item.published = true
    ∧ (f.item.tag_owned = false ∨ f.item.owner_permission = true ∨ .Grant ∈ f.plugins))

/-- What opens a tag to any other operation: it is one with a term permission
(create, update, edit, delete), and the viewer holds `administer categories`;
or the category is site wide and the viewer holds the term permission; or it
is owned, the viewer is signed in, the owner's plugin does not deny, and it
grants or the viewer holds the owner's declared permission. -/
def tag_write_open (f : AccessFacts) : Prop :=
  ∃ t, term_permission f.operation = some t
    ∧ (has_permission f.viewer ADMINISTER_CATEGORIES = true
      ∨ (f.item.tag_owned = false ∧ has_permission f.viewer t = true)
      ∨ (f.item.tag_owned = true ∧ f.viewer.authenticated = true ∧ .Deny ∉ f.plugins
        ∧ (.Grant ∈ f.plugins ∨ f.item.owner_permission = true)))

/-- What the tag rule needs to allow a view. -/
theorem step_tag_view_allowed {f : AccessFacts} (view : f.operation = "view")
    (h : (step_tag f).allowed = true) : tag_view_open f := by
  unfold step_tag at h; split at h
  · simp [deny] at h
  · simp only [view, beq_self_eq_true, ite_true] at h
    unfold tag_view at h; unfold tag_view_open
    repeat' split at h
    all_goals simp_all [allow, deny]

/-- What the tag rule needs to allow any operation but view. -/
theorem step_tag_write_allowed {f : AccessFacts} (not_view : f.operation ≠ "view")
    (h : (step_tag f).allowed = true) : tag_write_open f := by
  unfold step_tag at h; split at h
  · simp [deny] at h
  · have hv : (f.operation == "view") = false := by simpa using not_view
    simp only [hv, Bool.false_eq_true, ite_false] at h
    unfold tag_write_open
    split at h
    · simp [deny] at h
    · rename_i t ht
      refine ⟨t, ht, ?_⟩
      split at h
      · rename_i ha; exact Or.inl ha
      · unfold tag_write at h
        repeat' split at h
        all_goals simp_all [allow, deny]

/-- Every grant through which the tag rule allows anything. -/
theorem step_tag_allowed (f : AccessFacts) (h : (step_tag f).allowed = true) :
    (f.operation = "view" ∧ tag_view_open f)
    ∨ (f.operation ≠ "view" ∧ tag_write_open f) := by
  by_cases hv : f.operation = "view"
  · exact Or.inl ⟨hv, step_tag_view_allowed hv h⟩
  · exact Or.inr ⟨hv, step_tag_write_allowed hv h⟩

/-- The steps the menu link rule answers with. -/
def link_step : AccessStep → Bool
  | .LinkAdminister | .LinkFollow | .LinkDeny => true
  | _ => false

theorem step_link_answers (f : AccessFacts) :
    step_link f ∈ [allow .LinkAdminister, allow .LinkFollow, deny .LinkDeny] := by
  unfold step_link; repeat' split
  all_goals simp

/-- The menu link rule answers with a menu link step, and allows exactly when
that step is not its deny. -/
theorem step_link_step (f : AccessFacts) :
    link_step (step_link f).step = true
    ∧ ((step_link f).allowed = true ↔ (step_link f).step ≠ .LinkDeny) := by
  have h := step_link_answers f
  simp only [List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h <;> rw [h] <;> simp [allow, deny, link_step]

/-- The viewer may change the menus of the link's site: the link names the
permission for it, which it does only on its own site, and they hold it. -/
def edits_links (f : AccessFacts) : Prop :=
  ∃ permission, f.item.menu_permission = some permission
    ∧ has_permission f.viewer permission = true

/-- What opens a menu link: a view or one of the writes by who may change the
site's menus, or a view of a published link on Live by who may follow it. -/
def link_open (f : AccessFacts) : Prop :=
  (edits_links f ∧ (f.operation = "view" ∨ f.operation ∈ LINK_WRITES))
  ∨ (f.operation = "view" ∧ f.item.published = true ∧ f.item.target_viewable = true
      ∧ f.item.menu_permission.isSome = true ∧ f.stage.is_live = true)

/-- Every grant through which the menu link rule allows anything. -/
theorem step_link_allowed (f : AccessFacts) (h : (step_link f).allowed = true) :
    link_open f := by
  unfold step_link at h; unfold link_open edits_links
  split at h
  · simp [deny] at h
  · split at h
    · simp [deny] at h
    · rename_i hop
      have hop' : f.operation = "view" ∨ f.operation ∈ LINK_WRITES := by
        by_cases hv : f.operation = "view"
        · exact Or.inl hv
        · right; simpa [hv] using hop
      split at h
      · simp [deny] at h
      · rename_i permission hp
        split at h
        · rename_i hh; exact Or.inl ⟨⟨permission, hp, hh⟩, hop'⟩
        · split at h
          · rename_i hf
            simp only [Bool.and_eq_true, beq_iff_eq] at hf
            exact Or.inr ⟨hf.1.1.1, hf.1.1.2, hf.1.2, by simp [hp], hf.2⟩
          · simp [deny] at h

/-- The steps the profile rule answers with. -/
def profile_step : AccessStep → Bool
  | .ProfileOwn | .ProfileAdminister | .ProfileView | .ProfileDeny => true
  | _ => false

/-- The profile rule's four answers. -/
def profile_answers : List AccessDecision :=
  [allow .ProfileOwn, allow .ProfileAdminister, allow .ProfileView, deny .ProfileDeny]

theorem step_profile_answers (f : AccessFacts) : step_profile f ∈ profile_answers := by
  unfold step_profile profile_answers; repeat' split
  all_goals simp

/-- The profile rule answers with a profile step. -/
theorem step_profile_step (f : AccessFacts) : profile_step (step_profile f).step = true := by
  have h := step_profile_answers f
  simp only [profile_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h <;> rw [h] <;> rfl

/-- What opens a profile: a view, or one of the writes, by the person it is of
or by a holder of `administer users`; or a view, of an active account's, by a
holder of `access user profiles`. -/
def profile_open (f : AccessFacts) : Prop :=
  ((f.operation = "view" ∨ PROFILE_WRITES.contains f.operation = true)
    ∧ (viewer_is_author f.viewer f.item.author_id = true
      ∨ has_permission f.viewer ADMINISTER_USERS = true))
  ∨ (f.operation = "view" ∧ f.item.account_active = true
    ∧ has_permission f.viewer ACCESS_USER_PROFILES = true)

/-- Every grant through which the profile rule allows anything. -/
theorem step_profile_allowed (f : AccessFacts) (h : (step_profile f).allowed = true) :
    profile_open f := by
  unfold step_profile at h; unfold profile_open
  split at h
  · simp [deny] at h
  · split at h
    · simp [deny] at h
    · rename_i _ hop
      have op : f.operation = "view" ∨ PROFILE_WRITES.contains f.operation = true := by
        by_cases hv : f.operation = "view"
        · exact Or.inl hv
        · cases hw : PROFILE_WRITES.contains f.operation
          · exact absurd (by rw [hw]; simp [hv]) hop
          · exact Or.inr rfl
      split at h
      · rename_i ho; exact Or.inl ⟨op, Or.inl ho⟩
      · split at h
        · rename_i ha; exact Or.inl ⟨op, Or.inr ha⟩
        · split at h
          · rename_i hg
            simp only [Bool.and_eq_true, beq_iff_eq] at hg
            exact Or.inr ⟨hg.1.1, hg.1.2, hg.2⟩
          · simp [deny] at h

/-- The steps the translation rule answers with. -/
def translation_step : AccessStep → Bool
  | .TranslationPublished | .TranslationEdit | .TranslationTranslate | .TranslationDelete
  | .TranslationDeny => true
  | _ => false

/-- The translation rule's five answers. -/
def translation_answers : List AccessDecision :=
  [allow .TranslationPublished, allow .TranslationEdit, allow .TranslationTranslate,
    allow .TranslationDelete, deny .TranslationDeny]

theorem step_translation_answers (f : AccessFacts) :
    step_translation f ∈ translation_answers := by
  unfold step_translation translation_write translation_answers; repeat' split
  all_goals simp

/-- The translation rule answers with a translation step. -/
theorem step_translation_step (f : AccessFacts) :
    translation_step (step_translation f).step = true := by
  have h := step_translation_answers f
  simp only [translation_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h | h <;> rw [h] <;> rfl

/-- The viewer may translate the original `o`: they may edit it, or it is
content they may view and they hold `translate content`. -/
def translates (f : AccessFacts) (o : OriginalFacts) : Prop :=
  o.editable = true ∨ (o.content = true ∧ o.viewable = true
    ∧ has_permission f.viewer TRANSLATE_CONTENT = true)

/-- What opens a translation, by what the viewer may do with the original: a
view of a published one by who may view it; a view, or one of the writes, by who
may translate it; a deletion by who may delete it. -/
def translation_open (f : AccessFacts) : Prop :=
  ∃ o, f.item.original = some o ∧
    ((f.operation = "view" ∧ f.item.published = true ∧ o.viewable = true)
    ∨ ((f.operation = "view" ∨ f.operation ∈ TRANSLATION_WRITES) ∧ translates f o)
    ∨ (f.operation = "delete" ∧ o.deletable = true))

theorem translation_write_allowed {f : AccessFacts} {o : OriginalFacts}
    (h : (translation_write f.viewer o).allowed = true) : translates f o := by
  unfold translation_write at h; unfold translates
  split at h
  · rename_i he; exact Or.inl he
  · split at h
    · rename_i ht; simp only [Bool.and_eq_true] at ht
      exact Or.inr ⟨ht.1.1, ht.1.2, ht.2⟩
    · simp [deny] at h

/-- Every grant through which the translation rule allows anything. -/
theorem step_translation_allowed (f : AccessFacts) (h : (step_translation f).allowed = true) :
    translation_open f := by
  unfold step_translation at h; unfold translation_open
  split at h
  · simp [deny] at h
  · split at h
    · simp [deny] at h
    · rename_i o ho
      refine ⟨o, ho, ?_⟩
      split at h
      · rename_i hp; simp only [Bool.and_eq_true, beq_iff_eq] at hp
        exact Or.inl ⟨hp.1.1, hp.1.2, hp.2⟩
      · split at h
        · rename_i hw
          refine Or.inr (Or.inl ⟨?_, translation_write_allowed h⟩)
          simpa using hw
        · split at h
          · rename_i hd; simp only [Bool.and_eq_true, beq_iff_eq] at hd
            exact Or.inr (Or.inr hd)
          · simp [deny] at h

theorem step_stage_some {f d} (h : step_stage f = some d) :
    d = deny .StageMissing ∨ d = deny .InternalStageAnonymous := by
  unfold step_stage at h; split at h
  · simp_all
  · simp_all
  · split at h <;> simp_all

theorem step_stage_none {f} (h : step_stage f = none) :
    f.stage.is_missing = false ∧ ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false) := by
  unfold step_stage at h; split at h
  · simp_all
  · simp_all
  · rename_i heq; split at h
    · simp_all
    · rw [heq]; simp_all [stage_is_internal, StageFacts.is_missing]; cases ‹StageVisibilityFact› <;> simp_all

/-- A stage of another site than the item's is no stage of the item: whoever asks, for
whatever operation and kind, the rule answers as it does for a stage that does not
exist. -/
theorem stage_of_another_site_is_missing (f : AccessFacts) :
    decide_item_access { f with stage := .OfAnotherSite }
      = decide_item_access { f with stage := .Missing } := by
  rfl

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

/-- The viewer is the signed in author: a signed in person, never the
background principal. -/
def is_author (f : AccessFacts) : Prop :=
  f.viewer.authenticated = true ∧ f.viewer.background = false ∧ f.viewer.id = f.item.author_id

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
      else if viewer_is_author f.viewer f.item.author_id then
        if own_grant f then allow .RoleOwn
        else if f.operation == "view" && f.viewer.authenticated && !f.item.published
            && has_permission f.viewer VIEW_OWN_UNPUBLISHED
        then allow .RoleOwnUnpublished
        else deny .NoGrant
      else deny .NoGrant := rfl
  rw [e]; unfold is_author viewer_is_author
  cases any_grant f <;> cases own_grant f <;> cases f.viewer.authenticated <;>
    cases f.viewer.background <;>
    cases f.item.published <;> cases has_permission f.viewer VIEW_OWN_UNPUBLISHED <;>
    by_cases h1 : f.viewer.id = f.item.author_id <;> by_cases h2 : f.operation = "view" <;>
    simp [h1, h2, allow, deny]

/-- The seven ways the rule can end: the Kind step, then the six steps it
leaves a content item to. The six are stated as before the Kind step; on an
item the Kind step decides, the first holds. -/
theorem decide_cases (f : AccessFacts) :
    (step_bypass f = none ∧ step_kind f = some (decide_item_access f))
    ∨ step_bypass f = some (decide_item_access f)
    ∨ (step_bypass f = none ∧ step_stage f = some (decide_item_access f))
    ∨ (step_bypass f = none ∧ step_stage f = none ∧ step_groups f = some (decide_item_access f))
    ∨ (step_bypass f = none ∧ step_stage f = none ∧ step_groups f = none
        ∧ step_published f = some (decide_item_access f))
    ∨ (step_bypass f = none ∧ step_stage f = none ∧ step_groups f = none
        ∧ step_published f = none ∧ step_plugins f = some (decide_item_access f))
    ∨ (step_bypass f = none ∧ step_stage f = none ∧ step_groups f = none
        ∧ step_published f = none ∧ step_plugins f = none ∧ decide_item_access f = step_roles f) := by
  rw [decide_eq]
  cases step_bypass f <;> cases step_kind f <;> cases step_stage f <;> cases step_groups f <;>
    cases step_published f <;> cases step_plugins f <;> simp

/-- The steps that allow. -/
def allowing : AccessStep → Bool
  | .Bypass | .GroupAllow | .PublishedFastPath | .PluginGrant
  | .RoleAny | .RoleOwn | .RoleOwnUnpublished
  | .MediaAdminister | .MediaAny | .MediaOwn | .MediaUsedBy | .MediaCreate
  | .CommentPublished | .CommentOwn | .CommentAdminister | .CommentAny | .CommentCreate
  | .CommentPluginGrant
  | .TagSiteWide | .TagAdminister | .TagTermPermission | .TagOwnerPermission
  | .TagOwnerGrant
  | .LinkAdminister | .LinkFollow | .TileAdminister
  | .TranslationPublished | .TranslationEdit | .TranslationTranslate | .TranslationDelete
  | .ProfileOwn | .ProfileAdminister | .ProfileView => true
  | _ => false

theorem step_media_allowing (f : AccessFacts) :
    (step_media f).allowed = allowing (step_media f).step := by
  have h := step_media_answers f
  simp only [media_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h | h | h <;> rw [h] <;> rfl

theorem step_comment_allowing (f : AccessFacts) :
    (step_comment f).allowed = allowing (step_comment f).step := by
  have h := step_comment_answers f
  simp only [comment_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h | h | h | h | h <;> rw [h] <;> rfl

theorem step_tag_allowing (f : AccessFacts) :
    (step_tag f).allowed = allowing (step_tag f).step := by
  have h := step_tag_answers f
  simp only [tag_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h | h | h | h <;> rw [h] <;> rfl

theorem step_link_allowing (f : AccessFacts) :
    (step_link f).allowed = allowing (step_link f).step := by
  have h := step_link_answers f
  simp only [List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h <;> rw [h] <;> rfl

theorem step_tile_allowing (f : AccessFacts) :
    (step_tile f).allowed = allowing (step_tile f).step := by
  rcases step_tile_answers f with h | h <;> rw [h] <;> rfl

theorem step_profile_allowing (f : AccessFacts) :
    (step_profile f).allowed = allowing (step_profile f).step := by
  have h := step_profile_answers f
  simp only [profile_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h <;> rw [h] <;> rfl

theorem step_translation_allowing (f : AccessFacts) :
    (step_translation f).allowed = allowing (step_translation f).step := by
  have h := step_translation_answers f
  simp only [translation_answers, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h | h <;> rw [h] <;> rfl

theorem allowed_iff_step (f : AccessFacts) :
    (decide_item_access f).allowed = allowing (decide_item_access f).step := by
  rcases decide_cases f with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
  · rcases step_kind_some h with ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩
    · rw [h]; rfl
    · rw [h]; exact step_media_allowing f
    · rw [h]; exact step_comment_allowing f
    · rw [h]; exact step_tag_allowing f
    · rw [h]; exact step_link_allowing f
    · rw [h]; exact step_tile_allowing f
    · rw [h]; exact step_translation_allowing f
    · rw [h]; exact step_profile_allowing f
  · obtain ⟨h, _⟩ := step_bypass_some h; rw [h]; rfl
  · rcases step_stage_some h with h | h <;> rw [h] <;> rfl
  · rcases step_groups_some h with h | ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> rfl
  · obtain ⟨h, _⟩ := step_published_some h; rw [h]; rfl
  · rcases step_plugins_some h with ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> rfl
  · rw [h]; rcases step_roles_cases f with ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> rfl


/-! ## Lemmas: group rules -/

theorem exempt_false (d : GroupDecision) : exempt false d = d := by cases d <;> rfl

theorem exempt_true_ne_deny (d : GroupDecision) : exempt true d ≠ .Deny := by
  cases d <;> simp [exempt]

theorem exempt_allow (e : Bool) : exempt e .Allow = .Allow := by cases e <;> rfl

theorem exempt_ungoverned (e : Bool) : exempt e .Ungoverned = .Ungoverned := by cases e <;> rfl

/-- The administrator skips group rules. -/
theorem group_decision_of_skip {f : AccessFacts}
    (h : f.viewer.admin = true) :
    group_decision f = .Ungoverned := by simp [group_decision, h]

theorem group_decision_eq {f : AccessFacts} (ha : f.viewer.admin = false) :
    group_decision f = exempt (has_permission f.viewer BYPASS_GROUP_ACCESS) (governed_decision f) := by
  simp [group_decision, ha]

/-- A viewer no exemption reaches gets the governed answer itself. -/
theorem group_decision_plain {f : AccessFacts} (h : bypasses_groups f.viewer = false) :
    group_decision f = governed_decision f := by
  simp only [bypasses_groups, Bool.or_eq_false_iff] at h
  rw [group_decision_eq h.1, h.2, exempt_false]

theorem group_decision_unreadable {f : AccessFacts} (hu : f.groups = .Unreadable)
    (h : bypasses_groups f.viewer = false) : group_decision f = .Deny := by
  rw [group_decision_plain h]; simp [governed_decision, hu]

theorem group_decision_ne_deny_of_bypass {f : AccessFacts}
    (h : has_permission f.viewer BYPASS_GROUP_ACCESS = true) : group_decision f ≠ .Deny := by
  unfold group_decision; split
  · simp
  · rw [h]; exact exempt_true_ne_deny _

theorem step_groups_none_iff {f} : step_groups f = none ↔ group_decision f = .Ungoverned := by
  refine ⟨step_groups_none, fun h => ?_⟩
  unfold step_groups
  cases hg : f.groups
  · cases hb : bypasses_groups f.viewer
    · rw [group_decision_unreadable hg hb] at h; cases h
    · simp [GroupAccessFacts.is_unreadable, h]
  · simp [GroupAccessFacts.is_unreadable, h]

theorem enclosing_allow {f : AccessFacts} {gs : List GroupStanding} {op : String} :
    enclosing_decision f gs op = .Allow ↔
      ∃ g ∈ gs, governs g.group_type op = true
        ∧ allowed_by f g.group_type g.standing (content_clauses op) = true := by
  unfold enclosing_decision
  simp only [List.any_filter]
  split
  · rename_i h
    simp only [List.any_eq_true, Bool.and_eq_true] at h
    simp only [true_iff]
    obtain ⟨g, hg, h1, h2⟩ := h; exact ⟨g, hg, h1, h2⟩
  · rename_i h
    simp only [List.any_eq_true, Bool.and_eq_true, not_exists, not_and] at h
    constructor
    · intro h'; split at h' <;> cases h'
    · rintro ⟨g, hg, h1, h2⟩; exact absurd h2 (by simp [h g hg h1])

theorem enclosing_ungoverned {f : AccessFacts} {gs : List GroupStanding} {op : String} :
    enclosing_decision f gs op = .Ungoverned ↔ ∀ g ∈ gs, governs g.group_type op = false := by
  constructor
  · intro h g hg
    cases hgov : governs g.group_type op
    · rfl
    · exfalso
      have hne : (gs.filter fun g => governs g.group_type op).isEmpty = false := by
        cases he : (gs.filter fun g => governs g.group_type op).isEmpty
        · rfl
        · simp only [List.isEmpty_iff, List.filter_eq_nil_iff] at he; simp [he g hg] at hgov
      unfold enclosing_decision at h; dsimp only at h; rw [hne] at h
      split at h <;> simp at h
  · intro h
    have hf : (gs.filter fun g => governs g.group_type op) = [] := by
      simp only [List.filter_eq_nil_iff]; intro g hg; simp [h g hg]
    simp [enclosing_decision, hf]

/-- Where a governing group holds the item, the groups it is in allow or deny. -/
theorem enclosing_governed {f : AccessFacts} {gs : List GroupStanding} {op : String}
    (h : ∃ g ∈ gs, governs g.group_type op = true) :
    enclosing_decision f gs op = .Allow ∨ enclosing_decision f gs op = .Deny := by
  cases he : enclosing_decision f gs op
  · obtain ⟨g, hg, hgov⟩ := h
    rw [enclosing_ungoverned.mp he g hg] at hgov; cases hgov
  · exact Or.inl rfl
  · exact Or.inr rfl

/-- The anonymous floor is held only in a type that is not private. -/
theorem anonymous_floor_public {t : GroupTypeFacts} {p : String}
    (h : anonymous_floor_has t p = true) : t.«private» = false := by
  simp only [anonymous_floor_has, Bool.and_eq_true, Bool.not_eq_true'] at h
  exact h.1

/-- A group allows content only to an active member or through a type that
is not private. -/
theorem allowed_by_scope {f : AccessFacts} {g : GroupStanding} {cs : List Clause}
    (h : allowed_by f g.group_type g.standing cs = true) :
    g.standing.membership = .Active ∨ g.group_type.«private» = false := by
  simp only [allowed_by, List.any_eq_true, Bool.and_eq_true] at h
  obtain ⟨c, _, _, hscope⟩ := h
  unfold scope_has at hscope
  cases hm : g.standing.membership <;> simp_all [outsider_has]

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
    (no_bypass : f.viewer.admin = false)
    (no_group_allow : group_decision f ≠ .Allow)
    (no_fast_path : ¬(f.operation = "view" ∧ stage_is_internal f.stage = false
      ∧ f.item.published = true ∧ has_permission f.viewer ACCESS_CONTENT = true))
    (no_plugin_grant : ¬(f.plugins.any (grant_reaches_item f) = true ∧ .Deny ∉ f.plugins
      ∧ plugin_grant_counts f = true))
    (no_role_any : any_grant f = false)
    (no_role_own : is_author f → own_grant f = false ∧
      ¬(f.operation = "view" ∧ f.item.published = false
        ∧ has_permission f.viewer VIEW_OWN_UNPUBLISHED = true))
    (no_media_grant : f.item.kind = MEDIA_CODE →
      ¬(has_permission f.viewer ADMINISTER_MEDIA = true
        ∨ has_permission f.viewer ACCESS_MEDIA_OVERVIEW = true
        ∨ has_permission f.viewer EDIT_ANY_MEDIA = true
        ∨ has_permission f.viewer DELETE_ANY_MEDIA = true
        ∨ has_permission f.viewer CREATE_MEDIA = true
        ∨ viewer_is_author f.viewer f.item.author_id = true
        ∨ f.item.used_by_viewable = true))
    (no_comment_grant : f.item.kind = COMMENT_CODE →
      ¬((f.operation = "view" ∧ comment_view_open f)
        ∨ (f.operation ≠ "view" ∧ comment_write_open f)))
    (no_tag_grant : f.item.kind = TAG_CODE →
      ¬((f.operation = "view" ∧ tag_view_open f)
        ∨ (f.operation ≠ "view" ∧ tag_write_open f)))
    (no_link_grant : f.item.kind = MENU_LINK_CODE → ¬ link_open f)
    (no_tile_grant : f.item.kind = TILE_CODE →
      ¬(has_permission f.viewer ADMINISTER_SITE_TILES = true
        ∨ has_permission f.viewer ADMINISTER_SITE = true))
    (no_translation_grant : f.item.kind = TRANSLATION_CODE → ¬ translation_open f)
    (no_profile_grant : f.item.kind = PROFILE_CODE → ¬ profile_open f) :
    (decide_item_access f).allowed = false := by
  rw [allowed_iff_step]
  rcases decide_cases f with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
  · rcases step_kind_some h with ⟨h, _⟩ | ⟨h, hm⟩ | ⟨h, hm⟩ | ⟨h, hm⟩ | ⟨h, hm⟩ | ⟨h, hm⟩ | ⟨h, hm⟩ | ⟨h, hm⟩
    · rw [h]; rfl
    · rw [h, ← step_media_allowing]
      cases hx : (step_media f).allowed
      · rfl
      · exact absurd (step_media_allowed f hx) (no_media_grant hm)
    · rw [h, ← step_comment_allowing]
      cases hx : (step_comment f).allowed
      · rfl
      · exact absurd (step_comment_allowed f hx) (no_comment_grant hm)
    · rw [h, ← step_tag_allowing]
      cases hx : (step_tag f).allowed
      · rfl
      · exact absurd (step_tag_allowed f hx) (no_tag_grant hm)
    · rw [h, ← step_link_allowing]
      cases hx : (step_link f).allowed
      · rfl
      · exact absurd (step_link_allowed f hx) (no_link_grant hm)
    · rw [h, ← step_tile_allowing]
      cases hx : (step_tile f).allowed
      · rfl
      · exact absurd (step_tile_allowed hx) (no_tile_grant hm)
    · rw [h, ← step_translation_allowing]
      cases hx : (step_translation f).allowed
      · rfl
      · exact absurd (step_translation_allowed f hx) (no_translation_grant hm)
    · rw [h, ← step_profile_allowing]
      cases hx : (step_profile f).allowed
      · rfl
      · exact absurd (step_profile_allowed f hx) (no_profile_grant hm)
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

/-- The anonymous visitor is denied every operation on an item on an Internal
stage: by the stage step on content, by the media rule's own stage step on a
media item, by the comment rule's on a comment, by the tag rule's on a tag, by
the menu link rule's on a menu link, by the tile rule's on a tile, by the
translation rule's on a
translation, by the profile rule's on a profile, and by the Kind step, which decides first, on any other kind. -/
theorem anonymous_never_on_internal_stage (f : AccessFacts) (anon : anonymous f.viewer)
    (internal : stage_is_internal f.stage = true) :
    decide_item_access f =
      deny (if f.item.kind = CONTENT_CODE then .InternalStageAnonymous
        else if f.item.kind = MEDIA_CODE then .MediaDeny
        else if f.item.kind = COMMENT_CODE then .CommentDeny
        else if f.item.kind = TAG_CODE then .TagDeny
        else if f.item.kind = MENU_LINK_CODE then .LinkDeny
        else if f.item.kind = TILE_CODE then .TileDeny
        else if f.item.kind = TRANSLATION_CODE then .TranslationDeny
        else if f.item.kind = PROFILE_CODE then .ProfileDeny else .KindDeny) := by
  obtain ⟨hauth, hadmin, hbg⟩ := anon
  have hb : step_bypass f = none := step_bypass_none.mpr hadmin
  have hs : step_stage f = some (deny .InternalStageAnonymous) := by
    unfold step_stage
    cases hst : f.stage with
    | Missing => simp [hst, stage_is_internal] at internal
    | OfAnotherSite => simp [hst, stage_is_internal] at internal
    | Found _ v => cases v <;> simp_all [stage_is_internal]
  by_cases hk : f.item.kind = CONTENT_CODE
  · rw [decide_eq, hb, step_kind_none.mpr hk, hs]; simp [hk]
  · by_cases hm : f.item.kind = MEDIA_CODE
    · have hmd : step_media f = deny .MediaDeny := by
        unfold step_media; simp [internal, hauth]
      rw [decide_eq, hb, step_kind_media hm, hmd]; simp [hm, MEDIA_CODE, CONTENT_CODE]
    · by_cases hn : f.item.kind = COMMENT_CODE
      · have hcd : step_comment f = deny .CommentDeny := by
          unfold step_comment; simp [internal, hauth]
        rw [decide_eq, hb, step_kind_comment hn, hcd]
        simp [hn, COMMENT_CODE, MEDIA_CODE, CONTENT_CODE]
      · by_cases hg : f.item.kind = TAG_CODE
        · have hgd : step_tag f = deny .TagDeny := by
            unfold step_tag; simp [internal, hauth]
          rw [decide_eq, hb, step_kind_tag hg, hgd]
          simp [hg, TAG_CODE, COMMENT_CODE, MEDIA_CODE, CONTENT_CODE]
        · by_cases hl : f.item.kind = MENU_LINK_CODE
          · have hld : step_link f = deny .LinkDeny := by
              unfold step_link; simp [internal, hauth]
            rw [decide_eq, hb, step_kind_link hl, hld]
            simp [hl, MENU_LINK_CODE, TAG_CODE, COMMENT_CODE, MEDIA_CODE, CONTENT_CODE]
          · by_cases ht : f.item.kind = TILE_CODE
            · have htd : step_tile f = deny .TileDeny := by
                unfold step_tile; simp [internal, hauth]
              rw [decide_eq, hb, step_kind_tile ht, htd]
              simp [ht, TILE_CODE, MENU_LINK_CODE, TAG_CODE, COMMENT_CODE, MEDIA_CODE,
                CONTENT_CODE]
            · by_cases hr : f.item.kind = TRANSLATION_CODE
              · have hrd : step_translation f = deny .TranslationDeny := by
                  unfold step_translation; simp [internal, hauth]
                rw [decide_eq, hb, step_kind_translation hr, hrd]
                simp [hr, TRANSLATION_CODE, TILE_CODE, MENU_LINK_CODE, TAG_CODE, COMMENT_CODE,
                  MEDIA_CODE, CONTENT_CODE]
              · by_cases hp : f.item.kind = PROFILE_CODE
                · have hpd : step_profile f = deny .ProfileDeny := by
                    unfold step_profile; simp [internal, hauth]
                  rw [decide_eq, hb, step_kind_profile hp, hpd]
                  simp [hp, PROFILE_CODE, TRANSLATION_CODE, TILE_CODE, MENU_LINK_CODE, TAG_CODE,
                    COMMENT_CODE, MEDIA_CODE, CONTENT_CODE]
                · rw [decide_eq, hb, step_kind_other hk hm hn hg hl ht hr hp]
                  simp [hk, hm, hn, hg, hl, ht, hr, hp]

/-! ## Theorem 3: unpublished items -/

/-- Viewing an unpublished item: the fast path never decides it, and it is allowed exactly when one of six steps decides it with its condition holding, or, for a media item, the media rule allows it, or, for a comment, the comment rule does, or, for a tag, the tag rule does, or, for a menu link, the menu link rule does, or, for a tile, the tile rule does, or, for a translation, the translation rule does, or, for a profile, the profile rule does. -/
theorem unpublished_view (f : AccessFacts) (view : f.operation = "view")
    (unpublished : f.item.published = false) :
    (decide_item_access f).step ≠ .PublishedFastPath ∧
    ((decide_item_access f).allowed = true ↔
      ((decide_item_access f).step = .Bypass
        ∧ (f.viewer.admin = true))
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
        ∧ f.viewer.authenticated = true ∧ f.viewer.background = false
        ∧ f.viewer.id = f.item.author_id
        ∧ (has_permission f.viewer "view own content" = true
          ∨ has_permission f.viewer ("view own " ++ f.item.item_type) = true))
      ∨ ((decide_item_access f).step = .RoleOwnUnpublished
        ∧ f.viewer.authenticated = true ∧ f.viewer.background = false
        ∧ f.viewer.id = f.item.author_id
        ∧ has_permission f.viewer VIEW_OWN_UNPUBLISHED = true)
      ∨ (decide_item_access f = step_media f ∧ f.item.kind = MEDIA_CODE
        ∧ f.viewer.admin = false ∧ (step_media f).allowed = true)
      ∨ (decide_item_access f = step_comment f ∧ f.item.kind = COMMENT_CODE
        ∧ f.viewer.admin = false ∧ (step_comment f).allowed = true)
      ∨ (decide_item_access f = step_tag f ∧ f.item.kind = TAG_CODE
        ∧ f.viewer.admin = false ∧ (step_tag f).allowed = true)
      ∨ (decide_item_access f = step_link f ∧ f.item.kind = MENU_LINK_CODE
        ∧ f.viewer.admin = false ∧ (step_link f).allowed = true)
      ∨ (decide_item_access f = step_tile f ∧ f.item.kind = TILE_CODE
        ∧ f.viewer.admin = false ∧ (step_tile f).allowed = true)
      ∨ (decide_item_access f = step_translation f ∧ f.item.kind = TRANSLATION_CODE
        ∧ f.viewer.admin = false ∧ (step_translation f).allowed = true)
      ∨ (decide_item_access f = step_profile f ∧ f.item.kind = PROFILE_CODE
        ∧ f.viewer.admin = false ∧ (step_profile f).allowed = true)) := by
  have cases' := decide_cases f
  constructor
  · rcases cases' with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
    · rcases step_kind_some h with ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩
      · rw [h]; decide
      · rw [h]; intro he; have := (step_media_step f).1; rw [he] at this; simp [media_step] at this
      · rw [h]; intro he; have := (step_comment_step f).1; rw [he] at this; simp [comment_step] at this
      · rw [h]; intro he; have := (step_tag_step f).1; rw [he] at this; simp [tag_step] at this
      · rw [h]; intro he; have := (step_link_step f).1; rw [he] at this; simp [link_step] at this
      · rw [h]; rcases step_tile_answers f with ht | ht <;> rw [ht] <;> decide
      · rw [h]; intro he; have := step_translation_step f; rw [he] at this
        simp [translation_step] at this
      · rw [h]; intro he; have := step_profile_step f; rw [he] at this
        simp [profile_step] at this
    · rw [(step_bypass_some h).1]; decide
    · rcases step_stage_some h with h | h <;> rw [h] <;> decide
    · rcases step_groups_some h with h | ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> decide
    · have := (step_published_some h).2.2.2.1; simp_all
    · rcases step_plugins_some h with ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> decide
    · rw [h]; rcases step_roles_cases f with ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ <;> rw [h] <;> decide
  constructor
  · intro hallowed
    rcases cases' with ⟨hb0, h⟩ | h | ⟨_, h⟩ | ⟨_, hs, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, hg, _, h⟩ | ⟨_, _, _, _, _, h⟩
    · rcases step_kind_some h with ⟨hd, _⟩ | ⟨hd, hm⟩ | ⟨hd, hm⟩ | ⟨hd, hm⟩ | ⟨hd, hm⟩ | ⟨hd, hm⟩ | ⟨hd, hm⟩ | ⟨hd, hm⟩
      · rw [hd] at hallowed; simp [deny] at hallowed
      · right; right; right; right; right; right; left
        rw [hd] at hallowed
        exact ⟨hd, hm, step_bypass_none.mp hb0, hallowed⟩
      · right; right; right; right; right; right; right; left
        rw [hd] at hallowed
        exact ⟨hd, hm, step_bypass_none.mp hb0, hallowed⟩
      · right; right; right; right; right; right; right; right; left
        rw [hd] at hallowed
        exact ⟨hd, hm, step_bypass_none.mp hb0, hallowed⟩
      · right; right; right; right; right; right; right; right; right; left
        rw [hd] at hallowed
        exact ⟨hd, hm, step_bypass_none.mp hb0, hallowed⟩
      · right; right; right; right; right; right; right; right; right; right; left
        rw [hd] at hallowed
        exact ⟨hd, hm, step_bypass_none.mp hb0, hallowed⟩
      · right; right; right; right; right; right; right; right; right; right; right; left
        rw [hd] at hallowed
        exact ⟨hd, hm, step_bypass_none.mp hb0, hallowed⟩
      · right; right; right; right; right; right; right; right; right; right; right; right
        rw [hd] at hallowed
        exact ⟨hd, hm, step_bypass_none.mp hb0, hallowed⟩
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
      rcases step_roles_cases f with ⟨hr, ha⟩ | ⟨hr, _, ⟨hau, hbg, hid⟩, ho⟩ | ⟨hr, _, ⟨hau, hbg, hid⟩, _, _, _, hv⟩ | ⟨hr, _⟩
      · right; right; right; left; rw [hr]; exact ⟨rfl, (any_grant_view view).mp ha⟩
      · right; right; right; right; left; rw [hr]; exact ⟨rfl, hau, hbg, hid, (own_grant_view view).mp ho⟩
      · right; right; right; right; right; left; rw [hr]; exact ⟨rfl, hau, hbg, hid, hv⟩
      · rw [hr] at hallowed; simp [deny] at hallowed
  · rintro (⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _⟩ | ⟨h, _, _, ha⟩ | ⟨h, _, _, ha⟩
      | ⟨h, _, _, ha⟩ | ⟨h, _, _, ha⟩ | ⟨h, _, _, ha⟩ | ⟨h, _, _, ha⟩ | ⟨h, _, _, ha⟩)
    all_goals first | exact allowed_of_step h rfl | (rw [h]; exact ha)

/-- An anonymous visitor with no plugin unpublished grant, no group allow and no `view any` permission never sees an unpublished item. On a media item, nor without `administer media`, `access media overview`, `edit any media` or an item using it that they may view; on a comment, nor without `administer comments`; on a tag, nor without `administer categories`; on a menu link, nor without the permission that changes its site's menus; on a tile, nor without `administer site tiles` or `administer site`; on a translation, nor when they may not translate the original; on a profile, nor without `administer users` or, of an active account, `access user profiles`. -/
theorem anonymous_never_sees_unpublished (f : AccessFacts) (view : f.operation = "view")
    (unpublished : f.item.published = false) (anon : anonymous f.viewer)
    (no_plugin_grant : .GrantUnpublished ∉ f.plugins) (no_group_allow : group_decision f ≠ .Allow)
    (no_view_any : has_permission f.viewer "view any content" = false
      ∧ has_permission f.viewer ("view any " ++ f.item.item_type) = false
      ∧ has_permission f.viewer ("view " ++ f.item.item_type ++ " content") = false)
    (no_media : f.item.kind = MEDIA_CODE →
      has_permission f.viewer ADMINISTER_MEDIA = false
      ∧ has_permission f.viewer ACCESS_MEDIA_OVERVIEW = false
      ∧ has_permission f.viewer EDIT_ANY_MEDIA = false
      ∧ f.item.used_by_viewable = false)
    (no_comment : f.item.kind = COMMENT_CODE →
      has_permission f.viewer ADMINISTER_COMMENTS = false)
    (no_tag : f.item.kind = TAG_CODE →
      has_permission f.viewer ADMINISTER_CATEGORIES = false)
    (no_link : f.item.kind = MENU_LINK_CODE → ¬ edits_links f)
    (no_tile : f.item.kind = TILE_CODE →
      has_permission f.viewer ADMINISTER_SITE_TILES = false
      ∧ has_permission f.viewer ADMINISTER_SITE = false)
    (no_translation : f.item.kind = TRANSLATION_CODE →
      ∀ o, f.item.original = some o → ¬ translates f o)
    (no_profile : f.item.kind = PROFILE_CODE →
      has_permission f.viewer ADMINISTER_USERS = false
      ∧ ¬(f.item.account_active = true ∧ has_permission f.viewer ACCESS_USER_PROFILES = true)) :
    (decide_item_access f).allowed = false := by
  obtain ⟨hauth, hadmin, hbg⟩ := anon
  cases hd : (decide_item_access f).allowed
  · rfl
  · rcases ((unpublished_view f view unpublished).2.mp hd) with
      ⟨_, h⟩ | ⟨_, h, _⟩ | ⟨_, h, _⟩ | ⟨_, h⟩ | ⟨_, h, _⟩ | ⟨_, h, _⟩ | ⟨_, hm, _, ha⟩
      | ⟨_, hm, _, ha⟩ | ⟨_, hm, _, ha⟩ | ⟨_, hm, _, ha⟩ | ⟨_, hm, _, ha⟩ | ⟨_, hm, _, ha⟩
      | ⟨_, hm, _, ha⟩
    all_goals first
      | (rcases step_profile_allowed f (by assumption) with ⟨_, h | h⟩ | ⟨_, h1, h2⟩
         · simp [viewer_is_author, hauth] at h
         · rw [(no_profile hm).1] at h; cases h
         · exact absurd ⟨h1, h2⟩ (no_profile hm).2
         done)
      | (have ht : (step_tile f).allowed = true := by assumption
         rcases step_tile_allowed ht with h | h <;> simp_all; done)
      | (simp_all; done)
      | (rcases step_media_view_allowed view ha with h | h | h | h | h <;>
          simp_all [viewer_is_author]; done)
      | (rcases step_comment_view_allowed view ha with ⟨_, h | h | h⟩ <;>
          simp_all [viewer_is_author]; done)
      | (rcases step_tag_view_allowed view ha with h | ⟨h, _⟩ <;> simp_all; done)
      | (rcases step_link_allowed f ha with ⟨h, _⟩ | ⟨_, h, _⟩
         · exact absurd h (no_link hm)
         · simp_all
         done)
      | (rcases step_translation_allowed f ha with ⟨o, ho, ⟨_, h, _⟩ | ⟨_, h⟩ | ⟨h, _⟩⟩
         · simp_all
         · exact absurd h (no_translation hm o ho)
         · simp_all)

theorem step_stage_none_of {f : AccessFacts} (found : f.stage.is_missing = false)
    (h : ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false)) :
    step_stage f = none := by
  unfold step_stage
  cases hs : f.stage with
  | Missing => simp [hs, StageFacts.is_missing] at found
  | OfAnotherSite => simp [hs, StageFacts.is_missing] at found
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
    cases hfg : f.groups
    · rw [group_decision_unreadable hfg hu.2] at h; cases h
    · simp [hfg, GroupAccessFacts.is_unreadable] at hu
  · rw [h]

/-- Viewing an unpublished item is allowed whenever the facts open one of the six ways in and no earlier step closes it: the converse of `unpublished_view`, read from the facts alone. The Kind step closes every item but content to every viewer but the administrator. -/
theorem unpublished_view_allowed_when (f : AccessFacts) (view : f.operation = "view")
    (unpublished : f.item.published = false)
    (kind_content : f.viewer.admin = true ∨ f.item.kind = CONTENT_CODE)
    (opens :
      -- Bypass: the administrator.
      (f.viewer.admin = true)
      ∨ (f.stage.is_missing = false ∧ ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false)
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
              ∨ (f.viewer.authenticated = true ∧ f.viewer.background = false ∧ f.viewer.id = f.item.author_id
                ∧ (has_permission f.viewer "view own content" = true
                  ∨ has_permission f.viewer ("view own " ++ f.item.item_type) = true
                  ∨ has_permission f.viewer VIEW_OWN_UNPUBLISHED = true))))))) :
    (decide_item_access f).allowed = true := by
  rcases opens with hb | ⟨found, hint, hg | ⟨hu, hnd, hrest⟩⟩
  · rw [decide_eq]
    have : step_bypass f = some (allow .Bypass) := by
      unfold step_bypass; simp [hb]
    rw [this]; rfl
  · by_cases hb : f.viewer.admin = true
    · rw [decide_eq]
      have : step_bypass f = some (allow .Bypass) := by
        unfold step_bypass; simp [hb]
      rw [this]; rfl
    · have hbn : step_bypass f = none := step_bypass_none.mpr (by
        cases ha : f.viewer.admin <;> simp_all)
      rw [decide_eq, hbn, step_kind_none.mpr (kind_content.resolve_left hb),
        step_stage_none_of found hint, step_groups_of_allow hg]; rfl
  · by_cases hb : f.viewer.admin = true
    · rw [decide_eq]
      have : step_bypass f = some (allow .Bypass) := by
        unfold step_bypass; simp [hb]
      rw [this]; rfl
    · have hbn : step_bypass f = none := step_bypass_none.mpr (by
        cases ha : f.viewer.admin <;> simp_all)
      have hpub : step_published f = none :=
        step_published_none_of (fun ⟨_, _, h, _⟩ => by simp [unpublished] at h)
      rw [decide_eq, hbn, step_kind_none.mpr (kind_content.resolve_left hb),
        step_stage_none_of found hint, step_groups_none_iff.mpr hu, hpub]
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
          rcases hrest' with h1 | h1 | h1 | ⟨hau, hbg, hid, hperm⟩
          · have := (any_grant_view view).mpr (Or.inl h1); simp_all
          · have := (any_grant_view view).mpr (Or.inr (Or.inl h1)); simp_all
          · have := (any_grant_view view).mpr (Or.inr (Or.inr h1)); simp_all
          · obtain ⟨ho, hn⟩ := hown ⟨hau, hbg, hid⟩
            rcases hperm with h2 | h2 | h2
            · have := (own_grant_view view).mpr (Or.inl h2); simp_all
            · have := (own_grant_view view).mpr (Or.inr h2); simp_all
            · exact hn ⟨view, unpublished, h2⟩

/-! ## Theorem 4: a plugin's Deny -/

/-- A plugin's Deny beats every role grant: the answer is that Deny unless the bypass, the Kind step, the stage step, group rules on a governed item or the published fast path decided first, and on an item none of those decide, it is that Deny. -/
theorem plugin_deny_wins (f : AccessFacts) (deny_in : .Deny ∈ f.plugins) :
    (decide_item_access f = deny .PluginDeny
      ∨ (decide_item_access f).step = .Bypass
      ∨ step_stage f = some (decide_item_access f)
      ∨ (group_decision f ≠ .Ungoverned ∧ step_groups f = some (decide_item_access f))
      ∨ (decide_item_access f).step = .PublishedFastPath
      ∨ step_kind f = some (decide_item_access f))
    ∧ (f.viewer.admin = false
      → f.item.kind = CONTENT_CODE
      → f.stage.is_missing = false
      → ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false)
      → group_decision f = .Ungoverned
      → ¬(f.operation = "view" ∧ stage_is_internal f.stage = false ∧ f.item.published = true
          ∧ has_permission f.viewer ACCESS_CONTENT = true)
      → decide_item_access f = deny .PluginDeny) := by
  have hp : step_plugins f = some (deny .PluginDeny) := by
    simp [step_plugins, deny_in]
  constructor
  · rcases decide_cases f with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, hn, _⟩
    · right; right; right; right; right; exact h
    · right; left; rw [(step_bypass_some h).1]; rfl
    · right; right; left; exact h
    · right; right; right; left
      refine ⟨fun hu => ?_, h⟩
      rw [step_groups_none_iff.mpr hu] at h; cases h
    · right; right; right; right; left; rw [(step_published_some h).1]; rfl
    · left; rw [hp] at h; exact (Option.some.inj h).symm
    · rw [hp] at hn; cases hn
  · intro ha hk found hint hg hpub
    rw [decide_eq, step_bypass_none.mpr ha, step_kind_none.mpr hk, step_stage_none_of found hint,
      step_groups_none_iff.mpr hg, step_published_none_of hpub, hp]

/-! ## Theorem 5: private groups -/

theorem group_decision_no_groups (f : AccessFacts) :
    group_decision { f with groups := .none } = .Ungoverned := by
  unfold group_decision
  split
  · rfl
  · simp only [governed_decision, GroupAccessFacts.none]
    cases normalize_operation f.operation <;> simp [exempt_ungoverned]

/-- Two facts that differ only in groups, where neither's groups decide,
get the same answer. -/
theorem decide_without_groups {f : AccessFacts} (g : GroupAccessFacts)
    (h : step_groups f = none) (h' : step_groups { f with groups := g } = none) :
    decide_item_access f = decide_item_access { f with groups := g } := by
  rw [decide_eq, decide_eq, h, h']; rfl

theorem filter_isEmpty {α} (l : List α) (p : α → Bool) : (l.filter p).isEmpty = !l.any p := by
  cases h : l.any p <;> simp_all [List.isEmpty_iff, List.filter_eq_nil_iff]

/-- The governed answer on a view of an item listed in a governing group:
the groups it is in, and for a group item its own type's answer too, the
enclosing Deny dropped for its own active members. -/
theorem governed_listed {f : AccessFacts} (view : f.operation = "view")
    {own_type : Option GroupTypeFacts} {own_standing : Standing} {gs : List GroupStanding}
    (facts : f.groups = .Read own_type own_standing true gs) :
    governed_decision f = match own_type with
      | some t => combine (own_decision f t own_standing "view")
          (exempt (own_standing.membership == .Active) (enclosing_decision f gs "view"))
      | none => enclosing_decision f gs "view" := by
  have hop : normalize_operation f.operation = some "view" := by rw [view]; rfl
  unfold governed_decision
  simp only [facts, hop]
  cases own_type <;> rfl

/-- Private groups: a view of an item listed in a governing group, by a
viewer no exemption reaches, is allowed only when a governing group it is
in allows it to an active member or through a type that is not private,
or when the item is a group the viewer is an active member of; otherwise
it is group rules that allow it. This holds whether or not the item is
itself a group. A type that does not govern view hides nothing, the
administrator skips group rules, and
`bypass group access` keeps only what a group allows. A media item, a comment,
a tag, a menu link, a translation and a profile are decided by their own rules: a comment
is hidden with the item it is on (`comment_hidden_with_its_host`), and a
translation with its original (`translation_hidden_with_its_original`). -/
theorem private_groups (f : AccessFacts) (view : f.operation = "view")
    (not_media : f.item.kind ≠ MEDIA_CODE) (not_comment : f.item.kind ≠ COMMENT_CODE)
    (not_tag : f.item.kind ≠ TAG_CODE)
    (not_link : f.item.kind ≠ MENU_LINK_CODE) (not_tile : f.item.kind ≠ TILE_CODE)
    (not_translation : f.item.kind ≠ TRANSLATION_CODE) (not_profile : f.item.kind ≠ PROFILE_CODE)
    (own_type : Option GroupTypeFacts) (own_standing : Standing) (listed : Bool)
    (gs : List GroupStanding)
    (facts : f.groups = .Read own_type own_standing listed gs) :
    -- The rule.
    ((f.viewer.admin = false
        → has_permission f.viewer BYPASS_GROUP_ACCESS = false
        → listed = true → (∃ g ∈ gs, governs g.group_type "view" = true)
        → ((decide_item_access f).allowed = true →
            ((decide_item_access f).step = .GroupAllow
              ∧ ∃ g ∈ gs, governs g.group_type "view" = true
                ∧ allowed_by f g.group_type g.standing (content_clauses "view") = true
                ∧ (g.standing.membership = .Active ∨ g.group_type.«private» = false))
            ∨ (own_type.isSome = true ∧ own_standing.membership = .Active))
          ∧ ∀ g ∈ gs, governs g.group_type "view" = true
            → allowed_by f g.group_type g.standing (content_clauses "view") = true
            → g.standing.membership = .Active ∨ g.group_type.«private» = false)
    -- Limit 1: for an item that is not a group, a type that does not
    -- govern `view` hides nothing.
    ∧ (own_type = none → (∀ g ∈ gs, governs g.group_type "view" = false)
        → decide_item_access f = decide_item_access { f with groups := .none })
    -- Limit 2: the administrator skips group
    -- rules.
    ∧ ((f.viewer.admin = true)
        → decide_item_access f = decide_item_access { f with groups := .none })
    -- Limit 3: `bypass group access` drops a group's Deny: unless a group
    -- allows, the answer is the one without groups.
    ∧ (has_permission f.viewer BYPASS_GROUP_ACCESS = true → group_decision f ≠ .Allow
        → decide_item_access f = decide_item_access { f with groups := .none })) := by
  have none_none : step_groups { f with groups := .none } = none :=
    step_groups_none_iff.mpr (group_decision_no_groups f)
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro ha hbp hl governed
    subst hl
    have hbyp : bypasses_groups f.viewer = false := by simp [bypasses_groups, ha, hbp]
    have hgd := group_decision_plain hbyp
    rw [governed_listed view facts] at hgd
    have henc := enclosing_governed (f := f) governed
    refine ⟨fun hallowed => ?_, fun g _ _ hallow => allowed_by_scope hallow⟩
    by_cases hact : own_type.isSome = true ∧ own_standing.membership = .Active
    · exact Or.inr hact
    left
    -- Group rules govern: Allow only when the enclosing groups allow.
    have key : (group_decision f = .Allow ∨ group_decision f = .Deny)
        ∧ (group_decision f = .Allow → enclosing_decision f gs "view" = .Allow) := by
      rw [hgd]
      cases own_type with
      | none => exact ⟨henc, id⟩
      | some t =>
        have hna : (own_standing.membership == .Active) = false := by
          simp only [Option.isSome_some, true_and] at hact; simpa using hact
        simp only [hna, exempt_false]
        rcases henc with he | he <;> rw [he] <;>
          cases own_decision f t own_standing "view" <;> simp [combine]
    have hgs : step_groups f ≠ none := fun h => by
      have := step_groups_none h; rcases key.1 with k | k <;> rw [k] at this <;> cases this
    rcases decide_cases f with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, hn, _⟩ | ⟨_, _, hn, _⟩ | ⟨_, _, hn, _⟩
    · rcases step_kind_some h with ⟨hd, _⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩
      · rw [hd] at hallowed; cases hallowed
      · exact absurd hm not_media
      · exact absurd hm not_comment
      · exact absurd hm not_tag
      · exact absurd hm not_link
      · exact absurd hm not_tile
      · exact absurd hm not_translation
      · exact absurd hm not_profile
    · have := (step_bypass_some h).2; simp_all
    · rcases step_stage_some h with hd | hd <;> rw [hd] at hallowed <;> cases hallowed
    · rcases step_groups_some h with hd | ⟨hd, hg⟩ | ⟨hd, _⟩ <;> rw [hd] at hallowed
      · cases hallowed
      · obtain ⟨g, hg', hgov, hallow⟩ := enclosing_allow.mp (key.2 hg)
        exact ⟨by rw [hd]; rfl, g, hg', hgov, hallow, allowed_by_scope hallow⟩
      · cases hallowed
    all_goals exact absurd hn hgs
  · intro hown hnot
    refine decide_without_groups _ (step_groups_none_iff.mpr ?_) none_none
    subst hown
    unfold group_decision
    split
    · rfl
    · have hop : normalize_operation f.operation = some "view" := by rw [view]; rfl
      simp only [governed_decision, facts, hop]
      cases listed
      · simp [exempt_ungoverned]
      · simp [enclosing_ungoverned.mpr hnot, exempt_ungoverned]
  · intro hskip
    exact decide_without_groups _ (step_groups_none_iff.mpr (group_decision_of_skip hskip)) none_none
  · intro hbp hna
    have hu : group_decision f = .Ungoverned := by
      cases hg : group_decision f
      · rfl
      · exact absurd hg hna
      · exact absurd hg (group_decision_ne_deny_of_bypass hbp)
    exact decide_without_groups _ (step_groups_none_iff.mpr hu) none_none

/-- When every governing group holding an item is private, an outsider, a
pending member and an invited member of each never see it, unless the item
is a group they are an active member of: whether or not the item is itself
a group. -/
theorem private_group_content_hidden (f : AccessFacts) (view : f.operation = "view")
    (not_media : f.item.kind ≠ MEDIA_CODE) (not_comment : f.item.kind ≠ COMMENT_CODE)
    (not_tag : f.item.kind ≠ TAG_CODE)
    (not_link : f.item.kind ≠ MENU_LINK_CODE)
    (not_tile : f.item.kind ≠ TILE_CODE) (not_translation : f.item.kind ≠ TRANSLATION_CODE)
    (not_profile : f.item.kind ≠ PROFILE_CODE)
    (own_type : Option GroupTypeFacts) (own_standing : Standing) (gs : List GroupStanding)
    (facts : f.groups = .Read own_type own_standing true gs)
    (ha : f.viewer.admin = false)
    (hbp : has_permission f.viewer BYPASS_GROUP_ACCESS = false)
    (governed : ∃ g ∈ gs, governs g.group_type "view" = true)
    (all_private : ∀ g ∈ gs, governs g.group_type "view" = true →
      g.group_type.«private» = true
      ∧ g.standing.membership ∈ [.NotMember, .Pending, .Invited])
    (not_own_member : own_type.isSome = true → own_standing.membership ≠ .Active) :
    (decide_item_access f).allowed = false := by
  obtain ⟨rule, _, _, _⟩ :=
    private_groups f view not_media not_comment not_tag not_link not_tile not_translation not_profile
      own_type own_standing true gs facts
  obtain ⟨only_group, _⟩ := rule ha hbp rfl governed
  cases hallowed : (decide_item_access f).allowed
  · rfl
  · rcases only_group hallowed with ⟨_, g, hg, hgov, _, hact | hpub⟩ | ⟨hsome, hact⟩
    · have := (all_private g hg hgov).2; simp_all
    · have := (all_private g hg hgov).1; simp_all
    · exact absurd hact (not_own_member hsome)

/-- A private group hides a group item listed in it: a published club, whose
own type does not govern `view`, in a private team is not seen by an
outsider of the team with `access content`. -/
theorem private_group_hides_a_group_item :
    ∃ f : AccessFacts, f.operation = "view" ∧ bypasses_groups f.viewer = false
      ∧ f.item.published = true ∧ has_permission f.viewer ACCESS_CONTENT = true
      ∧ (∃ s gs, f.groups = .Read (some
          { machine_name := "club", «private» := false, governs := [], roles := [] }) s true gs
        ∧ ∀ g ∈ gs, g.group_type.«private» = true ∧ governs g.group_type "view" = true
          ∧ g.standing.membership = .NotMember)
      ∧ decide_item_access f = deny .GroupDeny := by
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
  exact ⟨f, rfl, by decide, rfl, by decide, ⟨_, _, rfl, by simp [team, governs]⟩, by decide⟩

/-- `bypass group access` never gets a group's Deny, whatever the facts. -/
theorem bypass_never_denies (f : AccessFacts)
    (bypass : has_permission f.viewer BYPASS_GROUP_ACCESS = true) :
    group_decision f ≠ .Deny ∧ (decide_item_access f).step ≠ .GroupDeny := by
  refine ⟨group_decision_ne_deny_of_bypass bypass, fun hstep => ?_⟩
  rcases decide_cases f with ⟨_, h⟩ | h | ⟨_, h⟩ | ⟨_, _, h⟩ | ⟨_, _, _, h⟩ | ⟨_, _, _, _, h⟩ | ⟨_, _, _, _, _, h⟩
  · rcases step_kind_some h with ⟨hd, _⟩ | ⟨hd, _⟩ | ⟨hd, _⟩ | ⟨hd, _⟩ | ⟨hd, _⟩ | ⟨hd, _⟩ | ⟨hd, _⟩ | ⟨hd, _⟩
    · rw [hd] at hstep; cases hstep
    · rw [hd] at hstep; have := (step_media_step f).1; rw [hstep] at this; simp [media_step] at this
    · rw [hd] at hstep; have := (step_comment_step f).1; rw [hstep] at this
      simp [comment_step] at this
    · rw [hd] at hstep; have := (step_tag_step f).1; rw [hstep] at this
      simp [tag_step] at this
    · rw [hd] at hstep; have := (step_link_step f).1; rw [hstep] at this
      simp [link_step] at this
    · rw [hd] at hstep; rcases step_tile_answers f with ht | ht <;> rw [ht] at hstep <;> cases hstep
    · rw [hd] at hstep; have := step_translation_step f; rw [hstep] at this
      simp [translation_step] at this
    · rw [hd] at hstep; have := step_profile_step f; rw [hstep] at this
      simp [profile_step] at this
  · rw [(step_bypass_some h).1] at hstep; cases hstep
  · rcases step_stage_some h with hd | hd <;> rw [hd] at hstep <;> cases hstep
  · rcases step_groups_some h with hd | ⟨hd, _⟩ | ⟨_, hg⟩
    · rw [hd] at hstep; cases hstep
    · rw [hd] at hstep; cases hstep
    · exact group_decision_ne_deny_of_bypass bypass hg
  · rw [(step_published_some h).1] at hstep; cases hstep
  · rcases step_plugins_some h with ⟨hd, _⟩ | ⟨hd, _⟩ <;> rw [hd] at hstep <;> cases hstep
  · rw [h] at hstep
    rcases step_roles_cases f with ⟨hr, _⟩ | ⟨hr, _⟩ | ⟨hr, _⟩ | ⟨hr, _⟩ <;> rw [hr] at hstep <;>
      cases hstep

/-- So `bypass group access` sees through a private group: the club in a
private team of `private_group_hides_a_group_item`, which its outsider is
denied, is shown to an outsider who also holds `bypass group access`. -/
theorem bypass_sees_through_a_private_group :
    ∃ f : AccessFacts, f.operation = "view"
      ∧ has_permission f.viewer BYPASS_GROUP_ACCESS = true
      ∧ (∃ s gs, f.groups = .Read (some
          { machine_name := "club", «private» := false, governs := [], roles := [] }) s true gs
        ∧ ∀ g ∈ gs, g.group_type.«private» = true ∧ governs g.group_type "view" = true
          ∧ g.standing.membership = .NotMember)
      ∧ decide_item_access f = allow .PublishedFastPath := by
  let team : GroupTypeFacts :=
    { machine_name := "team", «private» := true, governs := ["view"], roles := [] }
  let f : AccessFacts :=
    { operation := "view",
      viewer := { id := "u", authenticated := true, admin := false, background := false,
                  permissions := [ACCESS_CONTENT, BYPASS_GROUP_ACCESS], site_roles := [] },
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
    Bool.and_eq_true, List.contains_iff_mem] at h ⊢
  rcases h with h | ⟨ha, h⟩
  · exact Or.inl h
  · exact Or.inr ⟨ha, m.site_roles _ h⟩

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
  · simp only [ha, bne_self_eq_false, Bool.false_eq_true, ite_false, active_member_has,
      insider_has, Bool.or_eq_true, List.any_eq_true] at h ⊢
    rcases h with (h | h) | ⟨r, hr, hi⟩
    · exact Or.inl (Or.inl (m.mapped_mono h))
    · exact Or.inl (Or.inr h)
    · exact Or.inr ⟨r, hroles r hr, hi⟩
  · have hne : (s.membership != .Active) = true := by simp [ha]
    simp only [hne, ite_true, outsider_has, Bool.or_eq_true, Bool.and_eq_true] at h ⊢
    rcases h with ⟨hp, h | h⟩
    · exact ⟨hp, Or.inl (m.mapped_mono h)⟩
    · exact ⟨hp, Or.inr h⟩

theorem MoreGrants.meets_eq (c : Cond) : meets f' c = meets f c := by
  have hi := m.item; have ha := m.authenticated; have hid := m.id; have hb := m.background
  cases c <;> simp only [meets, viewer_is_author, hi, ha, hid, hb]

theorem MoreGrants.allowed_by_mono {t : GroupTypeFacts} {s s' : Standing} {cs : List Clause}
    (hs : s.le s') (h : allowed_by f t s cs = true) : allowed_by f' t s' cs = true := by
  simp only [allowed_by, List.any_eq_true, Bool.and_eq_true, List.all_eq_true] at h ⊢
  obtain ⟨c, hc, hconds, hscope⟩ := h
  exact ⟨c, hc, fun x hx => by rw [m.meets_eq]; exact hconds x hx, m.scope_mono hs hscope⟩

/-- `b` keeps what `a` grants: an Allow stays an Allow and what was not
denied is not denied. -/
def GroupDecision.keeps (a b : GroupDecision) : Prop :=
  (a = .Allow → b = .Allow) ∧ (a ≠ .Deny → b ≠ .Deny)

omit m in
theorem keeps_of {a b : GroupDecision} (h1 : a = .Allow → b = .Allow)
    (h2 : a = .Ungoverned → b = .Ungoverned) : a.keeps b := by
  refine ⟨h1, fun hn => ?_⟩
  cases a
  · rw [h2 rfl]; simp
  · rw [h1 rfl]; simp
  · exact absurd rfl hn

omit m in
theorem exempt_eq_allow {e : Bool} {d : GroupDecision} (h : exempt e d = .Allow) : d = .Allow := by
  cases e <;> cases d <;> simp_all [exempt]

theorem MoreGrants.own_mono (t : GroupTypeFacts) {s s' : Standing} (op : String) (hs : s.le s') :
    (own_decision f t s op).keeps (own_decision f' t s' op) := by
  unfold own_decision verdict
  split
  · simp [GroupDecision.keeps]
  · apply keeps_of
    · intro h; split at h
      · rename_i ha; simp [m.allowed_by_mono hs ha]
      · cases h
    · intro h; split at h <;> cases h

theorem MoreGrants.enclosing_mono {gs gs' : List GroupStanding} (op : String)
    (hgs : Pointwise GroupStanding.le gs gs') :
    (enclosing_decision f gs op).keeps (enclosing_decision f' gs' op) := by
  apply keeps_of
  · intro h
    obtain ⟨g, hg, hgov, hallow⟩ := enclosing_allow.mp h
    have hany : gs.any (fun g => governs g.group_type op
        && allowed_by f g.group_type g.standing (content_clauses op)) = true :=
      List.any_eq_true.mpr ⟨g, hg, by simp [hgov, hallow]⟩
    have := forall2_any (q := fun (g : GroupStanding) => governs g.group_type op &&
        allowed_by f' g.group_type g.standing (content_clauses op)) hgs
      (fun a b hab hp => by
        simp only [Bool.and_eq_true] at hp ⊢
        rw [hab.1]; exact ⟨hp.1, m.allowed_by_mono hab.2 hp.2⟩) hany
    obtain ⟨g', hg', hp'⟩ := List.any_eq_true.mp this
    simp only [Bool.and_eq_true] at hp'
    exact enclosing_allow.mpr ⟨g', hg', hp'.1, hp'.2⟩
  · intro h
    have e1 := forall2_any_eq (p := fun (g : GroupStanding) => governs g.group_type op)
      (q := fun (g : GroupStanding) => governs g.group_type op) hgs (fun a b hab => by rw [hab.1])
    have hn := enclosing_ungoverned.mp h
    have hf : gs.any (fun g => governs g.group_type op) = false := by
      simp only [List.any_eq_false]; intro g hg; simp [hn g hg]
    rw [e1] at hf
    exact enclosing_ungoverned.mpr fun g hg => by
      simp only [List.any_eq_false] at hf; simpa using hf g hg

omit m in
theorem combine_keeps {a b a' b' : GroupDecision} (h1 : a.keeps a') (h2 : b.keeps b') :
    (combine a b).keeps (combine a' b') := by
  unfold GroupDecision.keeps at *
  revert h1 h2
  cases a <;> cases b <;> cases a' <;> cases b' <;> decide

omit m in
theorem exempt_keeps (e : Bool) {a b : GroupDecision} (h : a.keeps b) :
    (exempt e a).keeps (exempt e b) := by
  unfold GroupDecision.keeps at *
  revert h
  cases e <;> cases a <;> cases b <;> decide

/-- Group rules for a viewer no exemption reaches: more grants keep an
Allow and never govern what was ungoverned. -/
theorem MoreGrants.governed_mono :
    (governed_decision f).keeps (governed_decision f') := by
  have hg := m.groups
  unfold governed_decision
  rw [m.operation]
  cases hfg : f.groups with
  | Unreadable =>
    cases hfg' : f'.groups with
    | Unreadable => simp [GroupDecision.keeps]
    | Read _ _ _ _ => simp [hfg, hfg', GroupAccessFacts.le] at hg
  | Read ot os lc gs =>
    cases hfg' : f'.groups with
    | Unreadable => simp [hfg, hfg', GroupAccessFacts.le] at hg
    | Read ot' os' lc' gs' =>
      simp only [hfg, hfg', GroupAccessFacts.le] at hg
      obtain ⟨hot, hos, hlc, hgs⟩ := hg
      subst hot hlc
      cases normalize_operation f.operation with
      | none => simp [GroupDecision.keeps]
      | some op =>
        simp only
        cases ot' with
        | some t =>
          cases lc'
          · simpa using m.own_mono t op hos
          · simp only [Bool.not_true, Bool.false_eq_true, ite_false]
            rw [hos.1]
            exact combine_keeps (m.own_mono t op hos) (exempt_keeps _ (m.enclosing_mono op hgs))
        | none =>
          cases lc'
          · simp [GroupDecision.keeps]
          · simpa using m.enclosing_mono op hgs

/-- More grants keep a group's Allow. -/
theorem MoreGrants.group_allow (h : group_decision f = .Allow) : group_decision f' = .Allow := by
  cases ha : f.viewer.admin
  · rw [group_decision_eq ha] at h
    rw [group_decision_eq (by rw [m.admin, ha]),
      m.governed_mono.1 (exempt_eq_allow h), exempt_allow]
  all_goals (rw [group_decision_of_skip (by simp [ha])] at h; cases h)

/-- More grants never make a group deny what it left ungoverned: gaining
`bypass group access` drops a Deny, and keeps an Allow. -/
theorem MoreGrants.group_ungoverned (h : group_decision f = .Ungoverned) :
    group_decision f' ≠ .Deny := by
  cases ha : f.viewer.admin
  · rw [group_decision_eq ha] at h
    rw [group_decision_eq (by rw [m.admin, ha])]
    cases hp : has_permission f.viewer BYPASS_GROUP_ACCESS
    · rw [hp, exempt_false] at h
      have := m.governed_mono.2 (by rw [h]; simp)
      cases hp' : has_permission f'.viewer BYPASS_GROUP_ACCESS
      · rw [exempt_false]; exact this
      · exact exempt_true_ne_deny _
    · rw [m.has_mono hp]; exact exempt_true_ne_deny _
  all_goals (rw [group_decision_of_skip (by simp [m.admin, ha])]; simp)

theorem MoreGrants.bypass_eq : step_bypass f' = step_bypass f := by
  unfold step_bypass; rw [m.admin]

theorem MoreGrants.kind_none (h : step_kind f = none) : step_kind f' = none := by
  rw [step_kind_none] at h ⊢; rw [m.item]; exact h

theorem MoreGrants.kind_media (h : f.item.kind = MEDIA_CODE) :
    step_kind f' = some (step_media f') := step_kind_media (by rw [m.item]; exact h)

theorem MoreGrants.kind_comment (h : f.item.kind = COMMENT_CODE) :
    step_kind f' = some (step_comment f') := step_kind_comment (by rw [m.item]; exact h)

theorem MoreGrants.kind_link (h : f.item.kind = MENU_LINK_CODE) :
    step_kind f' = some (step_link f') := step_kind_link (by rw [m.item]; exact h)

theorem MoreGrants.kind_tile (h : f.item.kind = TILE_CODE) :
    step_kind f' = some (step_tile f') := step_kind_tile (by rw [m.item]; exact h)
theorem MoreGrants.kind_translation (h : f.item.kind = TRANSLATION_CODE) :
    step_kind f' = some (step_translation f') :=
  step_kind_translation (by rw [m.item]; exact h)

theorem MoreGrants.kind_profile (h : f.item.kind = PROFILE_CODE) :
    step_kind f' = some (step_profile f') := step_kind_profile (by rw [m.item]; exact h)

theorem MoreGrants.author_eq :
    viewer_is_author f'.viewer f'.item.author_id = viewer_is_author f.viewer f.item.author_id := by
  simp [viewer_is_author, m.authenticated, m.background, m.id, m.item]

theorem MoreGrants.media_write_mono {a o : String} (h : (media_write f a o).allowed = true) :
    (media_write f' a o).allowed = true := by
  have hau := m.author_eq
  unfold media_write at h ⊢
  by_cases h1 : has_permission f.viewer ADMINISTER_MEDIA = true
  · simp [m.has_mono h1, allow]
  by_cases h2 : has_permission f.viewer a = true
  · by_cases h1' : has_permission f'.viewer ADMINISTER_MEDIA = true <;> simp [h1', m.has_mono h2, allow]
  · simp only [h1, h2] at h
    by_cases h3 : (viewer_is_author f.viewer f.item.author_id && has_permission f.viewer o) = true
    · have ⟨ha, ho⟩ := Bool.and_eq_true_iff.mp h3
      simp only [hau, ha, m.has_mono ho]
      repeat' split
      all_goals simp_all [allow, deny]
    · simp_all [allow, deny]

theorem MoreGrants.media_mono (h : (step_media f).allowed = true) :
    (step_media f').allowed = true := by
  have hau := m.author_eq
  unfold step_media at h ⊢
  rw [m.stage, m.authenticated]
  split at h
  · simp [deny] at h
  · rename_i hopen
    simp only [hopen, Bool.false_eq_true, ite_false]
    unfold media_op at h ⊢
    rw [m.operation]
    split at h
    · unfold media_view at h ⊢
      rw [hau, m.item]
      by_cases h1 : has_permission f.viewer ADMINISTER_MEDIA = true
      · simp [m.has_mono h1, allow]
      by_cases h2 : has_permission f.viewer ACCESS_MEDIA_OVERVIEW = true
      · by_cases h1' : has_permission f'.viewer ADMINISTER_MEDIA = true <;>
          simp [h1', m.has_mono h2, allow]
      by_cases h3 : has_permission f.viewer EDIT_ANY_MEDIA = true
      · by_cases h1' : has_permission f'.viewer ADMINISTER_MEDIA = true <;>
          by_cases h2' : has_permission f'.viewer ACCESS_MEDIA_OVERVIEW = true <;>
          simp [h1', h2', m.has_mono h3, allow]
      simp only [h1, h2, h3, Bool.false_eq_true, ite_false] at h
      repeat' split
      all_goals simp_all [allow, deny]
    · unfold media_create at h ⊢
      by_cases h1 : has_permission f.viewer ADMINISTER_MEDIA = true
      · simp [m.has_mono h1, allow]
      by_cases h2 : has_permission f.viewer CREATE_MEDIA = true
      · by_cases h1' : has_permission f'.viewer ADMINISTER_MEDIA = true <;>
          simp [h1', m.has_mono h2, allow]
      simp_all [allow, deny]
    · exact m.media_write_mono h
    · exact m.media_write_mono h
    · exact m.media_write_mono h
    · simp [deny] at h

theorem MoreGrants.comment_write_mono {o a : String} (h : (comment_write f o a).allowed = true) :
    (comment_write f' o a).allowed = true := by
  have hau := m.author_eq
  have hs := fun p => m.has_mono (p := p)
  unfold comment_write at h ⊢
  rw [hau]
  repeat' split
  all_goals first
    | rfl
    | (exfalso; repeat' split at h
       all_goals simp_all [allow, deny])

theorem MoreGrants.comment_mono (h : (step_comment f).allowed = true) :
    (step_comment f').allowed = true := by
  have hau := m.author_eq
  unfold step_comment at h ⊢
  rw [m.stage, m.authenticated, m.operation, m.plugins]
  split at h
  · simp [deny] at h
  · rename_i hopen
    simp only [hopen, Bool.false_eq_true, ite_false]
    split at h
    · rename_i hv; simp only [hv, ite_true]
      unfold comment_view at h ⊢
      rw [hau, m.item]
      by_cases h1 : has_permission f.viewer ADMINISTER_COMMENTS = true
      · simp only [h1, m.has_mono h1] at h ⊢; exact h
      · repeat' split at h
        all_goals simp_all [allow, deny]
    · rename_i hv; simp only [hv, Bool.false_eq_true, ite_false]
      split at h
      · simp [deny] at h
      · rename_i hd; simp only [hd, Bool.false_eq_true, ite_false]
        split at h
        · rename_i hg; simp only [hg, ite_true]; rfl
        · rename_i hg; simp only [hg, Bool.false_eq_true, ite_false]
          unfold comment_op at h ⊢
          rw [m.operation]
          split at h
          · unfold comment_create at h ⊢
            by_cases h1 : has_permission f.viewer POST_COMMENTS = true
            · simp [m.has_mono h1, allow]
            · simp [h1, deny] at h
          · exact m.comment_write_mono h
          · exact m.comment_write_mono h
          · exact m.comment_write_mono h
          · simp [deny] at h

theorem MoreGrants.kind_tag (h : f.item.kind = TAG_CODE) :
    step_kind f' = some (step_tag f') := step_kind_tag (by rw [m.item]; exact h)

theorem MoreGrants.tag_view_mono (h : (tag_view f).allowed = true) :
    (tag_view f').allowed = true := by
  unfold tag_view at h ⊢
  rw [m.item, m.plugins]
  by_cases a : has_permission f.viewer ADMINISTER_CATEGORIES = true
  · have a' := m.has_mono a
    cases hp : f.item.published <;> cases ho : f.item.tag_owned <;> simp_all [allow]
  · by_cases a' : has_permission f'.viewer ADMINISTER_CATEGORIES = true
    · cases hp : f.item.published <;> cases ho : f.item.tag_owned <;> simp_all [allow, deny]
    · have a0 : has_permission f.viewer ADMINISTER_CATEGORIES = false := by simpa using a
      have a1 : has_permission f'.viewer ADMINISTER_CATEGORIES = false := by simpa using a'
      simp only [a0, a1] at h ⊢; exact h

theorem MoreGrants.tag_write_mono {t : String} (h : (tag_write f t).allowed = true) :
    (tag_write f' t).allowed = true := by
  unfold tag_write at h ⊢
  rw [m.item, m.plugins, m.authenticated]
  by_cases a : has_permission f.viewer t = true
  · have a' := m.has_mono a
    simp only [a, a'] at h ⊢; exact h
  · by_cases a' : has_permission f'.viewer t = true
    · cases ho : f.item.tag_owned <;> simp_all [allow, deny]
    · have a0 : has_permission f.viewer t = false := by simpa using a
      have a1 : has_permission f'.viewer t = false := by simpa using a'
      simp only [a0, a1] at h ⊢; exact h

theorem MoreGrants.tag_mono (h : (step_tag f).allowed = true) :
    (step_tag f').allowed = true := by
  unfold step_tag at h ⊢
  rw [m.stage, m.authenticated, m.operation]
  split at h
  · simp [deny] at h
  · rename_i hopen
    simp only [hopen, Bool.false_eq_true, ite_false]
    split at h
    · rename_i hv; simp only [hv, ite_true]; exact m.tag_view_mono h
    · rename_i hv; simp only [hv, Bool.false_eq_true, ite_false]
      cases hop : term_permission f.operation with
      | none => simp [hop, deny] at h
      | some t =>
        simp only [hop] at h ⊢
        by_cases a : has_permission f.viewer ADMINISTER_CATEGORIES = true
        · simp [m.has_mono a, allow]
        · have a0 : has_permission f.viewer ADMINISTER_CATEGORIES = false := by simpa using a
          simp only [a0, Bool.false_eq_true, ite_false] at h
          by_cases a' : has_permission f'.viewer ADMINISTER_CATEGORIES = true
          · simp [a', allow]
          · have a1 : has_permission f'.viewer ADMINISTER_CATEGORIES = false := by simpa using a'
            simp only [a1, Bool.false_eq_true, ite_false]; exact m.tag_write_mono h

theorem MoreGrants.link_mono (h : (step_link f).allowed = true) :
    (step_link f').allowed = true := by
  unfold step_link at h ⊢
  rw [m.stage, m.authenticated, m.operation, m.item]
  split at h
  · simp [deny] at h
  · rename_i hopen
    simp only [hopen, Bool.false_eq_true, ite_false]
    split at h
    · simp [deny] at h
    · rename_i hop
      simp only [hop, Bool.false_eq_true, ite_false]
      split at h
      · simp [deny] at h
      · rename_i permission _
        by_cases h1 : has_permission f.viewer permission = true
        · simp [m.has_mono h1, allow]
        · simp only [h1, Bool.false_eq_true, ite_false] at h
          split
          · rfl
          · exact h

theorem MoreGrants.tile_mono (h : (step_tile f).allowed = true) :
    (step_tile f').allowed = true := by
  unfold step_tile at h ⊢
  rw [m.stage, m.authenticated, m.operation]
  split at h
  · simp [deny] at h
  · rename_i hopen
    simp only [hopen, Bool.false_eq_true, ite_false]
    split at h
    · rename_i hg
      have ⟨hop, hman⟩ := Bool.and_eq_true_iff.mp hg
      have hman' : manages_tiles f' = true := by
        unfold manages_tiles at hman ⊢
        rw [m.item]
        cases hp : f.item.tile_permission with
        | none => simp [hp] at hman
        | some p =>
          simp only [hp, Bool.and_eq_true] at hman ⊢
          exact ⟨hman.1, m.has_mono hman.2⟩
      simp [hop, hman', allow]
    · simp [deny] at h

theorem MoreGrants.translation_mono (h : (step_translation f).allowed = true) :
    (step_translation f').allowed = true := by
  unfold step_translation at h ⊢
  rw [m.stage, m.authenticated, m.operation, m.item]
  split at h
  · simp [deny] at h
  · rename_i hopen
    simp only [hopen, Bool.false_eq_true, ite_false]
    split at h
    · simp [deny] at h
    · rename_i o _
      split at h
      · rename_i hp; simp [hp, allow]
      · rename_i hp; simp only [hp, Bool.false_eq_true, ite_false]
        split at h
        · rename_i hw; simp only [hw, ite_true]
          unfold translation_write at h ⊢
          split at h
          · rename_i he; simp [he, allow]
          · rename_i he; simp only [he, Bool.false_eq_true, ite_false]
            split at h
            · rename_i ht; simp only [Bool.and_eq_true] at ht
              simp [ht.1.1, ht.1.2, m.has_mono ht.2, allow]
            · simp [deny] at h
        · rename_i hw; simp only [hw, Bool.false_eq_true, ite_false]
          exact h

theorem MoreGrants.profile_mono (h : (step_profile f).allowed = true) :
    (step_profile f').allowed = true := by
  unfold step_profile at h ⊢
  rw [m.stage, m.authenticated, m.operation, m.author_eq, m.item]
  split at h
  · simp [deny] at h
  · rename_i hopen
    simp only [hopen, Bool.false_eq_true, ite_false]
    split at h
    · simp [deny] at h
    · rename_i hop
      simp only [hop, Bool.false_eq_true, ite_false]
      split at h
      · rename_i ho; simp [ho, allow]
      · rename_i ho; simp only [ho, Bool.false_eq_true, ite_false]
        split at h
        · rename_i ha; simp [m.has_mono ha, allow]
        · split at h
          · rename_i hg
            simp only [Bool.and_eq_true] at hg
            split
            · rfl
            · simp [hg.1.1, hg.1.2, m.has_mono hg.2, allow]
          · simp [deny] at h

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

theorem MoreGrants.groups_allow (h : step_groups f = some (allow .GroupAllow)) :
    step_groups f' = some (allow .GroupAllow) := by
  rcases step_groups_some h with hd | ⟨_, hg⟩ | ⟨hd, _⟩
  · simp [allow, deny] at hd
  · exact step_groups_of_allow (m.group_allow hg)
  · simp [allow, deny] at hd

/-- Once group rules leave `f` to the later steps, they leave `f'` to them
too, or allow it. -/
theorem MoreGrants.groups_none (h : step_groups f = none) :
    step_groups f' = none ∨ step_groups f' = some (allow .GroupAllow) := by
  have hn := m.group_ungoverned (step_groups_none h)
  cases hg' : group_decision f' with
  | Ungoverned => exact Or.inl (step_groups_none_iff.mpr hg')
  | Allow => exact Or.inr (step_groups_of_allow hg')
  | Deny => exact absurd hg' hn

theorem MoreGrants.any_grant_mono (h : any_grant f = true) : any_grant f' = true := by
  simp only [any_grant, List.any_eq_true, m.operation, m.item] at h ⊢
  obtain ⟨g, hg, hh⟩ := h; exact ⟨g, hg, m.has_mono hh⟩

theorem MoreGrants.own_grant_mono (h : own_grant f = true) : own_grant f' = true := by
  simp only [own_grant, List.any_eq_true, m.operation, m.item] at h ⊢
  obtain ⟨g, hg, hh⟩ := h; exact ⟨g, hg, m.has_mono hh⟩

theorem MoreGrants.roles_mono (h : (step_roles f).allowed = true) :
    (step_roles f').allowed = true := by
  have ha : is_author f' ↔ is_author f := by simp [is_author, m.authenticated, m.background, m.id, m.item]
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

/-- More grants never take access away: a viewer with more site permissions
(`bypass group access` among them), site roles (and so more outsider and
insider group roles) or individual group roles is allowed whatever they were
allowed. -/
theorem more_grants_never_deny (f f' : AccessFacts) (more : MoreGrants f f')
    (allowed : (decide_item_access f).allowed = true) :
    (decide_item_access f').allowed = true := by
  have m := more
  -- A media item: the media rule decides both, and it is monotone.
  by_cases hmk : f.item.kind = MEDIA_CODE
  · cases ha : f.viewer.admin
    · have hd : decide_item_access f = step_media f := by
        rw [decide_eq, step_bypass_none.mpr ha, step_kind_media hmk]
      have hd' : decide_item_access f' = step_media f' := by
        rw [decide_eq, step_bypass_none.mpr (by rw [m.admin, ha]), m.kind_media hmk]
      rw [hd] at allowed; rw [hd']; exact m.media_mono allowed
    · have : step_bypass f' = some (allow .Bypass) := by simp [step_bypass, m.admin, ha]
      rw [decide_eq, this]; rfl
  -- A comment: the comment rule decides both, and it is monotone.
  by_cases hck : f.item.kind = COMMENT_CODE
  · cases ha : f.viewer.admin
    · have hd : decide_item_access f = step_comment f := by
        rw [decide_eq, step_bypass_none.mpr ha, step_kind_comment hck]
      have hd' : decide_item_access f' = step_comment f' := by
        rw [decide_eq, step_bypass_none.mpr (by rw [m.admin, ha]), m.kind_comment hck]
      rw [hd] at allowed; rw [hd']; exact m.comment_mono allowed
    · have : step_bypass f' = some (allow .Bypass) := by simp [step_bypass, m.admin, ha]
      rw [decide_eq, this]; rfl
  -- A tag: the tag rule decides both, and it is monotone.
  by_cases htk : f.item.kind = TAG_CODE
  · cases ha : f.viewer.admin
    · have hd : decide_item_access f = step_tag f := by
        rw [decide_eq, step_bypass_none.mpr ha, step_kind_tag htk]
      have hd' : decide_item_access f' = step_tag f' := by
        rw [decide_eq, step_bypass_none.mpr (by rw [m.admin, ha]), m.kind_tag htk]
      rw [hd] at allowed; rw [hd']; exact m.tag_mono allowed
    · have : step_bypass f' = some (allow .Bypass) := by simp [step_bypass, m.admin, ha]
      rw [decide_eq, this]; rfl
  -- A menu link: the menu link rule decides both, and it is monotone.
  by_cases hlk : f.item.kind = MENU_LINK_CODE
  · cases ha : f.viewer.admin
    · have hd : decide_item_access f = step_link f := by
        rw [decide_eq, step_bypass_none.mpr ha, step_kind_link hlk]
      have hd' : decide_item_access f' = step_link f' := by
        rw [decide_eq, step_bypass_none.mpr (by rw [m.admin, ha]), m.kind_link hlk]
      rw [hd] at allowed; rw [hd']; exact m.link_mono allowed
    · have : step_bypass f' = some (allow .Bypass) := by simp [step_bypass, m.admin, ha]
      rw [decide_eq, this]; rfl
  -- A tile: the tile rule decides both, and it is monotone.
  by_cases hik : f.item.kind = TILE_CODE
  · cases ha : f.viewer.admin
    · have hd : decide_item_access f = step_tile f := by
        rw [decide_eq, step_bypass_none.mpr ha, step_kind_tile hik]
      have hd' : decide_item_access f' = step_tile f' := by
        rw [decide_eq, step_bypass_none.mpr (by rw [m.admin, ha]), m.kind_tile hik]
      rw [hd] at allowed; rw [hd']; exact m.tile_mono allowed
    · have : step_bypass f' = some (allow .Bypass) := by simp [step_bypass, m.admin, ha]
      rw [decide_eq, this]; rfl
  -- A translation: the translation rule decides both, and it is monotone.
  by_cases hxk : f.item.kind = TRANSLATION_CODE
  · cases ha : f.viewer.admin
    · have hd : decide_item_access f = step_translation f := by
        rw [decide_eq, step_bypass_none.mpr ha, step_kind_translation hxk]
      have hd' : decide_item_access f' = step_translation f' := by
        rw [decide_eq, step_bypass_none.mpr (by rw [m.admin, ha]), m.kind_translation hxk]
      rw [hd] at allowed; rw [hd']; exact m.translation_mono allowed
    · have : step_bypass f' = some (allow .Bypass) := by simp [step_bypass, m.admin, ha]
      rw [decide_eq, this]; rfl
  -- A profile: the profile rule decides both, and it is monotone.
  by_cases hpk : f.item.kind = PROFILE_CODE
  · cases ha : f.viewer.admin
    · have hd : decide_item_access f = step_profile f := by
        rw [decide_eq, step_bypass_none.mpr ha, step_kind_profile hpk]
      have hd' : decide_item_access f' = step_profile f' := by
        rw [decide_eq, step_bypass_none.mpr (by rw [m.admin, ha]), m.kind_profile hpk]
      rw [hd] at allowed; rw [hd']; exact m.profile_mono allowed
    · have : step_bypass f' = some (allow .Bypass) := by simp [step_bypass, m.admin, ha]
      rw [decide_eq, this]; rfl
  -- Otherwise an allowed `f` is the administrator's or content: past the
  -- bypass, the Kind step leaves it to the later steps, and `f'` too.
  have kind_none : step_bypass f = none → step_kind f = none := by
    intro hb
    cases hk : step_kind f with
    | none => rfl
    | some d =>
      have : decide_item_access f = d := by rw [decide_eq, hb, hk]
      rcases step_kind_some hk with ⟨hd, _⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩
      · rw [this, hd] at allowed; cases allowed
      · exact absurd hm hmk
      · exact absurd hm hck
      · exact absurd hm htk
      · exact absurd hm hlk
      · exact absurd hm hik
      · exact absurd hm hxk
      · exact absurd hm hpk
  -- Once `f` passes steps 1 to 3, `f'` passes steps 1 and 2 and group rules
  -- either allow it or pass it on; if the fast path then allows `f'`, it is
  -- allowed.
  have past_groups : step_bypass f = none → step_stage f = none → step_groups f = none →
      (step_groups f' = none → step_published f' = none → (decide_item_access f').allowed = true) →
      (decide_item_access f').allowed = true := by
    intro hb hs hg k
    rcases m.groups_none hg with hg' | hg'
    · cases hp' : step_published f'
      · exact k hg' hp'
      · rename_i d'
        have : decide_item_access f' = d' := by
          rw [decide_eq, m.bypass_eq, hb, m.kind_none (kind_none hb), m.stage_eq, hs, hg', hp']
        rw [this, (step_published_some hp').1]; rfl
    · have : decide_item_access f' = allow .GroupAllow := by
        rw [decide_eq, m.bypass_eq, hb, m.kind_none (kind_none hb), m.stage_eq, hs, hg']
      rw [this]; rfl
  rcases decide_cases f with ⟨_, h⟩ | h | ⟨hb, h⟩ | ⟨hb, hs, h⟩ | ⟨hb, hs, hg, h⟩ | ⟨hb, hs, hg, hp, h⟩ | ⟨hb, hs, hg, hp, hpl, h⟩
  · rcases step_kind_some h with ⟨hd, _⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩ | ⟨_, hm⟩
    · rw [hd] at allowed; cases allowed
    · exact absurd hm hmk
    · exact absurd hm hck
    · exact absurd hm htk
    · exact absurd hm hlk
    · exact absurd hm hik
    · exact absurd hm hxk
    · exact absurd hm hpk
  · have : decide_item_access f' = decide_item_access f := by rw [decide_eq f', m.bypass_eq, h]
    rw [this]; exact allowed
  · rcases step_stage_some h with hd | hd <;> rw [hd] at allowed <;> cases allowed
  · rcases step_groups_some h with hd | ⟨hd, _⟩ | ⟨hd, _⟩
    · rw [hd] at allowed; cases allowed
    · have hsg' := m.groups_allow (by rw [h, hd])
      have : decide_item_access f' = allow .GroupAllow := by
        rw [decide_eq, m.bypass_eq, hb, m.kind_none (kind_none hb), m.stage_eq, hs, hsg']
      rw [this]; rfl
    · rw [hd] at allowed; cases allowed
  · refine past_groups hb hs hg fun _ hp' => ?_
    rw [m.published_mono h] at hp'; cases hp'
  · refine past_groups hb hs hg fun hg' hp' => ?_
    have : decide_item_access f' = decide_item_access f := by
      rw [decide_eq f', m.bypass_eq, hb, m.kind_none (kind_none hb), m.stage_eq, hs, hg', hp', m.plugins_eq, h]
    rw [this]; exact allowed
  · refine past_groups hb hs hg fun hg' hp' => ?_
    have : decide_item_access f' = step_roles f' := by
      rw [decide_eq f', m.bypass_eq, hb, m.kind_none (kind_none hb), m.stage_eq, hs, hg', hp', m.plugins_eq, hpl]
    rw [this]; rw [h] at allowed; exact m.roles_mono allowed

/-- A club type whose outsider role grants `view content` and which has no
insider role. -/
def outsider_club : GroupTypeFacts :=
  { machine_name := "club", «private» := false, governs := ["view"],
    roles := [{ name := "visitor", scope := .Outsider, site_roles := [AUTHENTICATED_ROLE],
                admin := false, permissions := ["view content"] }] }

/-- `MoreGrants` keeps each membership as it is: raising one to `Active` is
not a grant the rule is monotone in. An outsider of a club whose outsider
role grants `view content` and whose insider role grants nothing sees a
page in it, and loses it on becoming an active member. (This holds before
and after B480: the insider and outsider roles of a type are configured
independently.) -/
theorem active_membership_can_deny :
    ∃ f : AccessFacts,
      f.groups = .Read none ⟨.NotMember, []⟩ true [⟨outsider_club, ⟨.NotMember, []⟩⟩]
      ∧ (decide_item_access f).allowed = true
      ∧ (decide_item_access { f with groups := (.Read none ⟨.NotMember, []⟩ true
          [⟨outsider_club, ⟨.Active, []⟩⟩]) }).allowed = false := by
  let f : AccessFacts :=
    { operation := "view",
      viewer := { id := "u", authenticated := true, admin := false, background := false,
                  permissions := [], site_roles := [] },
      item := { id := "i", item_type := "page", author_id := "a", published := true },
      stage := .Found "live" .Public,
      groups := .Read none ⟨.NotMember, []⟩ true [⟨outsider_club, ⟨.NotMember, []⟩⟩],
      plugins := [] }
  exact ⟨f, rfl, by decide, by decide⟩


/-! ## Theorem 7: nobody sees less than the anonymous visitor (B485a) -/

/-- The standing of somebody who is not a member. -/
def notMember : Standing := ⟨.NotMember, []⟩

/-- The same group facts with every standing, the item's own included,
replaced by `notMember`. -/
def GroupAccessFacts.as_anonymous : GroupAccessFacts → GroupAccessFacts
  | .Unreadable => .Unreadable
  | .Read own_type _ listed gs =>
    .Read own_type notMember listed (gs.map fun g => ⟨g.group_type, notMember⟩)

/-- The same facts seen by the anonymous visitor `anon`, a member of nothing. -/
def AccessFacts.as_anonymous (f : AccessFacts) (anon : ViewerFacts) : AccessFacts :=
  { f with viewer := anon, groups := f.groups.as_anonymous }

theorem anonymous_holds {a : ViewerFacts} (ha : a.authenticated = false) {r : String}
    (h : holds_site_role a r = true) : r = ANONYMOUS_ROLE := by
  simp only [holds_site_role, implied_site_role, ha, Bool.false_eq_true, ite_false,
    Bool.false_and, Bool.or_false, beq_iff_eq] at h
  exact h

/-- What the anonymous visitor holds as an outsider is the anonymous floor. -/
theorem anonymous_outsider_floor {t : GroupTypeFacts} {a : ViewerFacts} {p : String}
    (ha : a.authenticated = false) (h : outsider_has t a p = true) :
    anonymous_floor_has t p = true := by
  simp only [outsider_has, Bool.and_eq_true, Bool.or_eq_true] at h
  obtain ⟨hpub, hm | hf⟩ := h
  · simp only [mapped_has, List.any_eq_true, Bool.and_eq_true] at hm
    obtain ⟨r, hr, ⟨hs, ⟨x, hx, hh⟩⟩, hg⟩ := hm
    have hx' := anonymous_holds ha hh
    subst hx'
    simp only [anonymous_floor_has, Bool.and_eq_true, List.any_eq_true]
    exact ⟨hpub, r, hr, ⟨hs, ANONYMOUS_ROLE, hx, by simp⟩, hg⟩
  · exact hf

/-- The role floor: whatever group permission the anonymous visitor holds in
a type as a non member, every viewer holds in it, signed in or not, whatever
their standing (not a member, pending, invited or active). -/
theorem role_floor (t : GroupTypeFacts) (anon v : ViewerFacts) (s : Standing) (p : String)
    (ha : anon.authenticated = false) (h : scope_has t anon notMember p = true) :
    scope_has t v s p = true := by
  have hfloor : anonymous_floor_has t p = true :=
    anonymous_outsider_floor ha (by simpa [scope_has, notMember] using h)
  have hpub := anonymous_floor_public hfloor
  unfold scope_has
  split <;> simp [outsider_has, active_member_has, hfloor, hpub]

theorem as_anonymous_meets {f : AccessFacts} {anon : ViewerFacts} (ha : anon.authenticated = false)
    {c : Cond} (h : meets (f.as_anonymous anon) c = true) : meets f c = true := by
  cases c <;> simp_all [meets, viewer_is_author, AccessFacts.as_anonymous]

theorem as_anonymous_allowed_by {f : AccessFacts} {anon : ViewerFacts}
    (ha : anon.authenticated = false) {t : GroupTypeFacts} {s : Standing} {cs : List Clause}
    (h : allowed_by (f.as_anonymous anon) t notMember cs = true) : allowed_by f t s cs = true := by
  simp only [allowed_by, List.any_eq_true, Bool.and_eq_true, List.all_eq_true] at h ⊢
  obtain ⟨c, hc, hconds, hscope⟩ := h
  exact ⟨c, hc, fun x hx => as_anonymous_meets ha (hconds x hx),
    role_floor t anon f.viewer s c.permission ha hscope⟩

theorem as_anonymous_own {f : AccessFacts} {anon : ViewerFacts} (ha : anon.authenticated = false)
    (t : GroupTypeFacts) (s : Standing) (op : String) :
    (own_decision (f.as_anonymous anon) t notMember op).keeps (own_decision f t s op) := by
  unfold own_decision verdict
  split
  · simp [GroupDecision.keeps]
  · apply keeps_of
    · intro h; split at h
      · rename_i hab; simp [as_anonymous_allowed_by ha hab]
      · cases h
    · intro h; split at h <;> cases h

theorem as_anonymous_enclosing {f : AccessFacts} {anon : ViewerFacts}
    (ha : anon.authenticated = false) (gs : List GroupStanding) (op : String) :
    (enclosing_decision (f.as_anonymous anon)
        (gs.map fun g => ⟨g.group_type, notMember⟩) op).keeps
      (enclosing_decision f gs op) := by
  apply keeps_of
  · intro h
    obtain ⟨g, hg, hgov, hallow⟩ := enclosing_allow.mp h
    obtain ⟨g0, hg0, rfl⟩ := List.mem_map.mp hg
    exact enclosing_allow.mpr ⟨g0, hg0, hgov, as_anonymous_allowed_by ha hallow⟩
  · intro h
    have hn := enclosing_ungoverned.mp h
    exact enclosing_ungoverned.mpr fun g hg =>
      hn ⟨g.group_type, notMember⟩ (List.mem_map.mpr ⟨g, hg, rfl⟩)

theorem exempt_none_keeps (e : Bool) {a b : GroupDecision} (h : a.keeps b) :
    (exempt false a).keeps (exempt e b) := by
  unfold GroupDecision.keeps at *
  revert h
  cases e <;> cases a <;> cases b <;> decide

theorem as_anonymous_governed {f : AccessFacts} {anon : ViewerFacts}
    (ha : anon.authenticated = false) :
    (governed_decision (f.as_anonymous anon)).keeps (governed_decision f) := by
  unfold governed_decision
  have hop : (f.as_anonymous anon).operation = f.operation := rfl
  rw [hop]
  cases hfg : f.groups with
  | Unreadable =>
    have : (f.as_anonymous anon).groups = .Unreadable := by
      simp [AccessFacts.as_anonymous, hfg, GroupAccessFacts.as_anonymous]
    simp [this, GroupDecision.keeps]
  | Read ot os lc gs =>
    have : (f.as_anonymous anon).groups =
        .Read ot notMember lc (gs.map fun g => ⟨g.group_type, notMember⟩) := by
      simp [AccessFacts.as_anonymous, hfg, GroupAccessFacts.as_anonymous]
    rw [this]
    cases normalize_operation f.operation with
    | none => simp [GroupDecision.keeps]
    | some op =>
      simp only
      cases ot with
      | some t =>
        cases lc
        · simpa using as_anonymous_own ha t os op
        · simp only [Bool.not_true, Bool.false_eq_true, ite_false]
          have hna : (notMember.membership == .Active) = false := rfl
          rw [hna]
          exact combine_keeps (as_anonymous_own ha t os op)
            (exempt_none_keeps _ (as_anonymous_enclosing ha gs op))
      | none =>
        cases lc
        · simp [GroupDecision.keeps]
        · simpa using as_anonymous_enclosing ha gs op

/-- The group floor: where group rules allow the anonymous visitor, a member
of nothing, an operation on an item, they never deny it to the viewer of the
same facts, whoever that viewer is and whatever their standing in each group.
A signed in person, a pending, invited or active member never sees less of a
group or its content than the anonymous visitor does. -/
theorem group_floor (f : AccessFacts) (anon : ViewerFacts) (ha : anon.authenticated = false)
    (h : group_decision (f.as_anonymous anon) = .Allow) : group_decision f ≠ .Deny := by
  cases hfa : f.viewer.admin
  · rw [group_decision_eq hfa]
    cases haa : anon.admin
    · have ha' : (f.as_anonymous anon).viewer.admin = false := haa
      rw [group_decision_eq ha'] at h
      rw [as_anonymous_governed ha |>.1 (exempt_eq_allow h), exempt_allow]
      simp
    all_goals
      rw [group_decision_of_skip (f := f.as_anonymous anon)
        (by simp [AccessFacts.as_anonymous, haa])] at h
      cases h
  all_goals rw [group_decision_of_skip (by simp [hfa])]; simp

/-! ## Theorem 8: the Kind step (BG11 part 6), the media rule (BG15 part 4), the
comment rule (BG11 part 8), the tag rule (BG11 part 12), the menu link rule
(BG15 part 18), the tile rule (BG15 part 13), the translation rule (BG167) and the
profile rule (BG11 part 14) -/

/-- Every item of a kind but content, media, comment, tag, menu link, tile,
translation and profile is denied, at the Kind step,
to every viewer but the administrator, whom the bypass lets through: whatever
they hold, no role grant for content (`view any content`, `edit any content`,
`{op} any {type}`), no plugin, no group and no stage reaches it, and the
background principal is no exception. A form submission is such an item, so it
is never visible to a viewer without a grant on its form, the administrator
aside: no kind but media, comment, tag, menu link, tile, translation and
profile has a grant yet. -/
theorem non_content_denied (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (other_kind : f.item.kind ≠ CONTENT_CODE) (not_media : f.item.kind ≠ MEDIA_CODE)
    (not_comment : f.item.kind ≠ COMMENT_CODE) (not_tag : f.item.kind ≠ TAG_CODE)
    (not_link : f.item.kind ≠ MENU_LINK_CODE) (not_tile : f.item.kind ≠ TILE_CODE)
    (not_translation : f.item.kind ≠ TRANSLATION_CODE)
    (not_profile : f.item.kind ≠ PROFILE_CODE) :
    decide_item_access f = deny .KindDeny := by
  rw [decide_eq, step_bypass_none.mpr not_admin,
    step_kind_other other_kind not_media not_comment not_tag not_link not_tile not_translation
      not_profile]

/-- A media item is decided by the media rule alone, for every viewer but the
administrator: no content grant, group, plugin answer or later step reaches it. -/
theorem media_decided_by_its_rule (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (media : f.item.kind = MEDIA_CODE) :
    decide_item_access f = step_media f := by
  rw [decide_eq, step_bypass_none.mpr not_admin, step_kind_media media]

/-- A media item is visible to a viewer only if the viewer is the
administrator, holds `administer media`, `edit any media` or `access media
overview`, is its signed in author, or an item using it is visible to them
(`used_by_viewable`). -/
theorem media_visible_only_if (f : AccessFacts) (view : f.operation = "view")
    (media : f.item.kind = MEDIA_CODE) (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true
    ∨ has_permission f.viewer ADMINISTER_MEDIA = true
    ∨ has_permission f.viewer EDIT_ANY_MEDIA = true
    ∨ has_permission f.viewer ACCESS_MEDIA_OVERVIEW = true
    ∨ (f.viewer.authenticated = true ∧ f.viewer.background = false
        ∧ f.viewer.id = f.item.author_id)
    ∨ f.item.used_by_viewable = true := by
  cases ha : f.viewer.admin
  · right
    rw [media_decided_by_its_rule f ha media] at allowed
    rcases step_media_view_allowed view allowed with h | h | h | h | h
    · exact Or.inl h
    · exact Or.inr (Or.inr (Or.inl h))
    · exact Or.inr (Or.inl h)
    · right; right; right; left; simp [viewer_is_author] at h; exact ⟨h.1.1, h.1.2, h.2⟩
    · right; right; right; right; exact h
  · left; rfl

/-- No content grant reaches a media item: a viewer who is not the
administrator, holds none of the media permissions, is not its author and sees
no item using it is denied every operation, whatever content grants, plugin
answers and group standing they have. -/
theorem no_content_grant_reaches_media (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (media : f.item.kind = MEDIA_CODE)
    (no_media_grant : has_permission f.viewer ADMINISTER_MEDIA = false
      ∧ has_permission f.viewer ACCESS_MEDIA_OVERVIEW = false
      ∧ has_permission f.viewer EDIT_ANY_MEDIA = false
      ∧ has_permission f.viewer DELETE_ANY_MEDIA = false
      ∧ has_permission f.viewer CREATE_MEDIA = false)
    (not_author : viewer_is_author f.viewer f.item.author_id = false)
    (unused : f.item.used_by_viewable = false) :
    (decide_item_access f).allowed = false := by
  rw [media_decided_by_its_rule f not_admin media]
  cases h : (step_media f).allowed
  · rfl
  · obtain ⟨h1, h2, h3, h4, h5⟩ := no_media_grant
    rcases step_media_allowed f h with h | h | h | h | h | h | h <;> simp_all

/-- A comment is decided by the comment rule alone, for every viewer but the
administrator: no content grant, group or later step reaches it. -/
theorem comment_decided_by_its_rule (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (comment : f.item.kind = COMMENT_CODE) :
    decide_item_access f = step_comment f := by
  rw [decide_eq, step_bypass_none.mpr not_admin, step_kind_comment comment]

/-- A comment is visible to a viewer only if the viewer is the administrator,
or may view the item it is on (`host_viewable`) and the comment is published,
the viewer its signed in author, or the viewer holds `administer comments`. -/
theorem comment_visible_only_if (f : AccessFacts) (view : f.operation = "view")
    (comment : f.item.kind = COMMENT_CODE) (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true
    ∨ (f.item.host_viewable = true
      ∧ (f.item.published = true
        ∨ (f.viewer.authenticated = true ∧ f.viewer.background = false
          ∧ f.viewer.id = f.item.author_id)
        ∨ has_permission f.viewer ADMINISTER_COMMENTS = true)) := by
  cases ha : f.viewer.admin
  · right
    rw [comment_decided_by_its_rule f ha comment] at allowed
    obtain ⟨hh, h | h | h⟩ := step_comment_view_allowed view allowed
    · exact ⟨hh, Or.inl h⟩
    · simp [viewer_is_author] at h
      exact ⟨hh, Or.inr (Or.inl ⟨h.1.1, h.1.2, h.2⟩)⟩
    · exact ⟨hh, Or.inr (Or.inr h)⟩
  · left; rfl

/-- The converse: on a stage the viewer may read, those facts are enough. No
plugin and no group can hide a comment from who may view the item it is on. -/
theorem comment_visible_when (f : AccessFacts) (view : f.operation = "view")
    (comment : f.item.kind = COMMENT_CODE) (found : f.stage.is_missing = false)
    (readable : ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false))
    (opens : comment_view_open f) : (decide_item_access f).allowed = true := by
  cases ha : f.viewer.admin
  · rw [comment_decided_by_its_rule f ha comment]
    have hs : (f.stage.is_missing
        || (stage_is_internal f.stage && !f.viewer.authenticated)) = false := by
      cases hst : f.stage with
      | Missing => simp [hst, StageFacts.is_missing] at found
      | OfAnotherSite => simp [hst, StageFacts.is_missing] at found
      | Found _ _ => simp_all [StageFacts.is_missing]
    obtain ⟨hh, ho⟩ := opens
    unfold step_comment comment_view
    simp only [hs, view, hh]
    rcases ho with h | h | h <;> simp only [h] <;> (repeat' split) <;> simp_all [allow]
  · rw [decide_eq]
    have : step_bypass f = some (allow .Bypass) := by simp [step_bypass, ha]
    rw [this]; rfl

/-- A comment is hidden with the item it is on: who may not view that item, for
its private group, its draft state or any other reason, does not see a comment
on it, not its author nor a holder of `administer comments`. -/
theorem comment_hidden_with_its_host (f : AccessFacts) (view : f.operation = "view")
    (not_admin : f.viewer.admin = false) (comment : f.item.kind = COMMENT_CODE)
    (hidden : f.item.host_viewable = false) :
    decide_item_access f = deny .CommentDeny := by
  rw [comment_decided_by_its_rule f not_admin comment]
  unfold step_comment comment_view
  simp [view, hidden]

/-- An unpublished comment is seen only by its signed in author and a holder
of `administer comments`, the administrator aside. -/
theorem unpublished_comment_hidden (f : AccessFacts) (view : f.operation = "view")
    (not_admin : f.viewer.admin = false) (comment : f.item.kind = COMMENT_CODE)
    (unpublished : f.item.published = false)
    (not_author : viewer_is_author f.viewer f.item.author_id = false)
    (no_administer : has_permission f.viewer ADMINISTER_COMMENTS = false) :
    (decide_item_access f).allowed = false := by
  rw [comment_decided_by_its_rule f not_admin comment]
  cases h : (step_comment f).allowed
  · rfl
  · obtain ⟨_, h | h | h⟩ := step_comment_view_allowed view h <;> simp_all

/-- No content grant reaches a comment: the answer reads, of what the viewer
holds, the six comment permissions alone, and nothing of the groups or of the
item's type. Two sets of facts that agree on those, on the viewer's identity,
on the comment, the stage, the operation and the plugins' answers get the same
answer, whatever content permissions, site roles and group standing they
differ in. -/
theorem no_content_grant_reaches_a_comment (f f' : AccessFacts)
    (not_admin : f.viewer.admin = false) (not_admin' : f'.viewer.admin = false)
    (comment : f.item.kind = COMMENT_CODE) (comment' : f'.item.kind = COMMENT_CODE)
    (same_operation : f'.operation = f.operation) (same_stage : f'.stage = f.stage)
    (same_plugins : f'.plugins = f.plugins)
    (same_published : f'.item.published = f.item.published)
    (same_host : f'.item.host_viewable = f.item.host_viewable)
    (same_authenticated : f'.viewer.authenticated = f.viewer.authenticated)
    (same_author : viewer_is_author f'.viewer f'.item.author_id
      = viewer_is_author f.viewer f.item.author_id)
    (same_grants : ∀ p ∈ [ADMINISTER_COMMENTS, POST_COMMENTS, EDIT_OWN_COMMENTS,
        DELETE_OWN_COMMENTS, EDIT_ANY_COMMENT, DELETE_ANY_COMMENT],
      has_permission f'.viewer p = has_permission f.viewer p) :
    decide_item_access f' = decide_item_access f := by
  rw [comment_decided_by_its_rule f not_admin comment,
    comment_decided_by_its_rule f' not_admin' comment']
  simp only [List.mem_cons, List.mem_nil_iff, or_false, forall_eq_or_imp, forall_eq] at same_grants
  obtain ⟨h1, h2, h3, h4, h5, h6⟩ := same_grants
  unfold step_comment comment_op comment_view comment_create comment_write
  simp only [same_operation, same_stage, same_plugins, same_published, same_host,
    same_authenticated, same_author, h1, h2, h3, h4, h5, h6]

/-- So a viewer who is not the administrator, holds none of the comment
permissions, is not its author and whom no plugin grants is denied every
operation but the view of a published comment on an item they may view,
whatever content grants and group standing they have. -/
theorem comment_denied_without_a_comment_grant (f : AccessFacts)
    (not_admin : f.viewer.admin = false) (comment : f.item.kind = COMMENT_CODE)
    (no_comment_grant : has_permission f.viewer ADMINISTER_COMMENTS = false
      ∧ has_permission f.viewer EDIT_ANY_COMMENT = false
      ∧ has_permission f.viewer DELETE_ANY_COMMENT = false
      ∧ has_permission f.viewer POST_COMMENTS = false)
    (not_author : viewer_is_author f.viewer f.item.author_id = false)
    (no_plugin_grant : .Grant ∉ f.plugins)
    (not_open : ¬(f.operation = "view" ∧ f.item.host_viewable = true
      ∧ f.item.published = true)) :
    (decide_item_access f).allowed = false := by
  rw [comment_decided_by_its_rule f not_admin comment]
  cases h : (step_comment f).allowed
  · rfl
  · obtain ⟨h1, h2, h3, h4⟩ := no_comment_grant
    rcases step_comment_allowed f h with ⟨hv, hh, h | h | h⟩ | ⟨_, _, h | h | h | h | h | ⟨h, _⟩⟩ <;>
      simp_all

/-- A plugin's Deny (`tap_comment_access`) denies every operation on a comment
but the view, whatever the viewer holds, the administrator aside: the answer is
that Deny, or the stage's. -/
theorem comment_plugin_deny_wins (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (comment : f.item.kind = COMMENT_CODE) (not_view : f.operation ≠ "view")
    (deny_in : .Deny ∈ f.plugins) :
    decide_item_access f = deny .CommentPluginDeny
    ∨ decide_item_access f = deny .CommentDeny := by
  rw [comment_decided_by_its_rule f not_admin comment]
  have hv : (f.operation == "view") = false := by simpa using not_view
  have hd : f.plugins.contains .Deny = true := by simpa using deny_in
  unfold step_comment
  simp only [hv, hd, Bool.false_eq_true, ite_false, ite_true]
  split <;> simp

/-- A view of a comment asks no plugin: their answers change nothing. -/
theorem comment_view_ignores_plugins (f : AccessFacts) (comment : f.item.kind = COMMENT_CODE)
    (view : f.operation = "view") (plugins : List PluginVerdict) :
    decide_item_access { f with plugins := plugins } = decide_item_access f := by
  cases ha : f.viewer.admin
  · rw [comment_decided_by_its_rule f ha comment,
      comment_decided_by_its_rule { f with plugins := plugins } ha comment]
    unfold step_comment comment_view
    simp [view]
  · have h1 : step_bypass f = some (allow .Bypass) := by simp [step_bypass, ha]
    have h2 : step_bypass { f with plugins := plugins } = some (allow .Bypass) := by
      simp [step_bypass, ha]
    rw [decide_eq, decide_eq, h1, h2]

/-- A menu link is decided by the menu link rule alone, for every viewer but the
administrator: no content grant, group, plugin answer or later step reaches
it. -/
theorem link_decided_by_its_rule (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (link : f.item.kind = MENU_LINK_CODE) :
    decide_item_access f = step_link f := by
  rw [decide_eq, step_bypass_none.mpr not_admin, step_kind_link link]

/-- A menu link is visible to a viewer only if the viewer is the administrator,
or holds the permission that changes the menus of its site, or the link is
enabled and on Live and they may follow it. -/
theorem link_visible_only_if (f : AccessFacts) (link : f.item.kind = MENU_LINK_CODE)
    (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true ∨ edits_links f
    ∨ (f.item.published = true ∧ f.item.target_viewable = true
        ∧ f.stage.is_live = true) := by
  cases ha : f.viewer.admin
  · right
    rw [link_decided_by_its_rule f ha link] at allowed
    rcases step_link_allowed f allowed with ⟨h, _⟩ | ⟨_, h1, h2, _, h3⟩
    · exact Or.inl h
    · exact Or.inr ⟨h1, h2, h3⟩
  · left; rfl

/-- Conversely, an enabled link of the site is shown to who may follow it,
while it is on Live. -/
theorem link_visible_when (f : AccessFacts) (view : f.operation = "view")
    (link : f.item.kind = MENU_LINK_CODE) (live : f.stage.is_live = true)
    (stage_open : ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false))
    (here : f.item.menu_permission.isSome = true)
    (enabled : f.item.published = true) (follow : f.item.target_viewable = true) :
    (decide_item_access f).allowed = true := by
  cases ha : f.viewer.admin
  · rw [link_decided_by_its_rule f ha link]
    have hm : f.stage.is_missing = false := by
      cases hs : f.stage with
      | Missing => simp [hs, StageFacts.is_live] at live
      | OfAnotherSite => simp [hs, StageFacts.is_live] at live
      | Found _ _ => rfl
    have hi : (stage_is_internal f.stage && !f.viewer.authenticated) = false := by
      cases h1 : stage_is_internal f.stage <;> cases h2 : f.viewer.authenticated <;> simp_all
    obtain ⟨permission, hp⟩ := Option.isSome_iff_exists.mp here
    unfold step_link
    simp only [hm, hi, view, hp, enabled, follow, live, Bool.or_false, Bool.false_eq_true, ite_false,
      beq_self_eq_true, Bool.not_true, Bool.false_and, Bool.and_true]
    split <;> rfl
  · have : step_bypass f = some (allow .Bypass) := by simp [step_bypass, ha]
    rw [decide_eq, this]; rfl

/-- A menu link is made, changed and deleted by the holders of the permission
that changes the menus of its site, the administrator aside, and by nobody
else: not its author, and not who may follow it. -/
theorem link_changed_only_by_menu_editors (f : AccessFacts) (not_view : f.operation ≠ "view")
    (link : f.item.kind = MENU_LINK_CODE) (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true ∨ edits_links f := by
  cases ha : f.viewer.admin
  · right
    rw [link_decided_by_its_rule f ha link] at allowed
    rcases step_link_allowed f allowed with ⟨h, _⟩ | ⟨h, _⟩
    · exact h
    · exact absurd h not_view
  · left; rfl

/-- A link of a site the request is not on, which names no permission, is
nobody's but the administrator's, whatever they hold. -/
theorem link_of_another_site_is_closed (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (link : f.item.kind = MENU_LINK_CODE) (elsewhere : f.item.menu_permission = none) :
    decide_item_access f = deny .LinkDeny := by
  rw [link_decided_by_its_rule f not_admin link]
  unfold step_link; rw [elsewhere]; repeat' split
  all_goals simp_all

/-- No content grant reaches a menu link: the answer reads, of what the viewer
holds, the one permission the link names, and nothing of the groups, of the
plugins' answers, or of the item's type and author. Two sets of facts that agree
on that, on whether the viewer is signed in, on the link, the stage and the
operation get the same answer, whatever else they differ in. -/
theorem no_content_grant_reaches_a_link (f f' : AccessFacts)
    (not_admin : f.viewer.admin = false) (not_admin' : f'.viewer.admin = false)
    (link : f.item.kind = MENU_LINK_CODE) (link' : f'.item.kind = MENU_LINK_CODE)
    (same_operation : f'.operation = f.operation) (same_stage : f'.stage = f.stage)
    (same_published : f'.item.published = f.item.published)
    (same_target : f'.item.target_viewable = f.item.target_viewable)
    (same_permission : f'.item.menu_permission = f.item.menu_permission)
    (same_authenticated : f'.viewer.authenticated = f.viewer.authenticated)
    (same_grant : ∀ p, f.item.menu_permission = some p →
      has_permission f'.viewer p = has_permission f.viewer p) :
    decide_item_access f' = decide_item_access f := by
  rw [link_decided_by_its_rule f not_admin link, link_decided_by_its_rule f' not_admin' link']
  unfold step_link
  rw [same_operation, same_stage, same_published, same_target, same_permission,
    same_authenticated]
  cases hp : f.item.menu_permission with
  | none => rfl
  | some p => simp only [same_grant p hp]

/-- A translation is decided by the translation rule alone, for every viewer but
the administrator: no content grant, group, plugin answer or later step reaches
it. -/
theorem translation_decided_by_its_rule (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (translation : f.item.kind = TRANSLATION_CODE) :
    decide_item_access f = step_translation f := by
  rw [decide_eq, step_bypass_none.mpr not_admin, step_kind_translation translation]

/-- A translation is visible to a viewer only if the viewer is the administrator,
or it is published and they may view the original, or they may translate the
original. -/
theorem translation_visible_only_if (f : AccessFacts) (view : f.operation = "view")
    (translation : f.item.kind = TRANSLATION_CODE)
    (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true
    ∨ ∃ o, f.item.original = some o
      ∧ ((f.item.published = true ∧ o.viewable = true) ∨ translates f o) := by
  cases ha : f.viewer.admin
  · right
    rw [translation_decided_by_its_rule f ha translation] at allowed
    obtain ⟨o, ho, ⟨_, hp, hv⟩ | ⟨_, ht⟩ | ⟨hd, _⟩⟩ := step_translation_allowed f allowed
    · exact ⟨o, ho, Or.inl ⟨hp, hv⟩⟩
    · exact ⟨o, ho, Or.inr ht⟩
    · rw [view] at hd; simp at hd
  · left; rfl

/-- A translation is hidden with its original: who may neither view nor edit the
original sees no translation of it, whatever else they hold. -/
theorem translation_hidden_with_its_original (f : AccessFacts) (view : f.operation = "view")
    (not_admin : f.viewer.admin = false) (translation : f.item.kind = TRANSLATION_CODE)
    (hidden : ∀ o, f.item.original = some o → o.viewable = false ∧ o.editable = false) :
    (decide_item_access f).allowed = false := by
  cases hd : (decide_item_access f).allowed
  · rfl
  · rcases translation_visible_only_if f view translation hd with
      h | ⟨o, ho, ⟨_, hv⟩ | he | ⟨_, hv, _⟩⟩
    · rw [not_admin] at h; cases h
    · rw [(hidden o ho).1] at hv; cases hv
    · rw [(hidden o ho).2] at he; cases he
    · rw [(hidden o ho).1] at hv; cases hv

/-- Conversely, a published translation is shown to who may view the original, on
a stage that is open to them. -/
theorem translation_visible_when (f : AccessFacts) (view : f.operation = "view")
    (translation : f.item.kind = TRANSLATION_CODE) (found : f.stage.is_missing = false)
    (stage_open : ¬(stage_is_internal f.stage = true ∧ f.viewer.authenticated = false))
    (o : OriginalFacts) (original : f.item.original = some o)
    (published : f.item.published = true) (viewable : o.viewable = true) :
    (decide_item_access f).allowed = true := by
  cases ha : f.viewer.admin
  · rw [translation_decided_by_its_rule f ha translation]
    have hm : f.stage.is_missing = false := found
    have hi : (stage_is_internal f.stage && !f.viewer.authenticated) = false := by
      cases h1 : stage_is_internal f.stage <;> cases h2 : f.viewer.authenticated <;> simp_all
    unfold step_translation
    simp [hm, hi, view, original, published, viewable, allow]
  · have : step_bypass f = some (allow .Bypass) := by simp [step_bypass, ha]
    rw [decide_eq, this]; rfl

/-- A translation is written by who may translate the original and deleted by who
may delete it, the administrator aside, and by nobody else: not its author, and
not who may only read it. -/
theorem translation_changed_only_by (f : AccessFacts) (not_view : f.operation ≠ "view")
    (translation : f.item.kind = TRANSLATION_CODE)
    (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true
    ∨ ∃ o, f.item.original = some o
      ∧ ((f.operation ∈ TRANSLATION_WRITES ∧ translates f o)
        ∨ (f.operation = "delete" ∧ o.deletable = true)) := by
  cases ha : f.viewer.admin
  · right
    rw [translation_decided_by_its_rule f ha translation] at allowed
    obtain ⟨o, ho, ⟨hv, _⟩ | ⟨hv | hw, ht⟩ | hd⟩ := step_translation_allowed f allowed
    · exact absurd hv not_view
    · exact absurd hv not_view
    · exact ⟨o, ho, Or.inl ⟨hw, ht⟩⟩
    · exact ⟨o, ho, Or.inr hd⟩
  · left; rfl

/-- `translate content` is a content grant: it opens no translation of an item
that is not content to who may not edit that item. -/
theorem translate_content_reaches_content_alone (f : AccessFacts)
    (not_admin : f.viewer.admin = false) (translation : f.item.kind = TRANSLATION_CODE)
    (write : f.operation ∈ TRANSLATION_WRITES)
    (o : OriginalFacts) (original : f.item.original = some o)
    (not_content : o.content = false) (not_editable : o.editable = false) :
    (decide_item_access f).allowed = false := by
  have not_view : f.operation ≠ "view" := fun h => by
    rw [h] at write; simp [TRANSLATION_WRITES] at write
  have not_delete : f.operation ≠ "delete" := fun h => by
    rw [h] at write; simp [TRANSLATION_WRITES] at write
  cases hd : (decide_item_access f).allowed
  · rfl
  · rcases translation_changed_only_by f not_view translation hd with
      h | ⟨o', ho, ⟨_, he | ⟨hc, _⟩⟩ | ⟨h, _⟩⟩
    · rw [not_admin] at h; cases h
    · rw [original] at ho; cases ho; rw [not_editable] at he; cases he
    · rw [original] at ho; cases ho; rw [not_content] at hc; cases hc
    · exact absurd h not_delete

/-- No other grant reaches a translation: the answer reads, of what the viewer
holds, `translate content` alone, and nothing of the groups, of the plugins'
answers, or of the translation's own type and author. Two sets of facts that
agree on that, on whether the viewer is signed in, on the original, the stage and
the operation get the same answer, whatever else they differ in. -/
theorem no_other_grant_reaches_a_translation (f f' : AccessFacts)
    (not_admin : f.viewer.admin = false) (not_admin' : f'.viewer.admin = false)
    (translation : f.item.kind = TRANSLATION_CODE)
    (translation' : f'.item.kind = TRANSLATION_CODE)
    (same_operation : f'.operation = f.operation) (same_stage : f'.stage = f.stage)
    (same_published : f'.item.published = f.item.published)
    (same_original : f'.item.original = f.item.original)
    (same_authenticated : f'.viewer.authenticated = f.viewer.authenticated)
    (same_grant : has_permission f'.viewer TRANSLATE_CONTENT
      = has_permission f.viewer TRANSLATE_CONTENT) :
    decide_item_access f' = decide_item_access f := by
  rw [translation_decided_by_its_rule f not_admin translation,
    translation_decided_by_its_rule f' not_admin' translation']
  unfold step_translation translation_write
  rw [same_operation, same_stage, same_published, same_original, same_authenticated, same_grant]

/-- Whatever the rule allows is the administrator's, a content item's, a media
item's by the media rule, a comment's by the comment rule, a tag's by the tag
rule, a menu link's by the menu link rule, a tile's by the tile rule, a
translation's by the translation rule, or a profile's by the profile rule. -/
theorem allowed_only_admin_or_content (f : AccessFacts)
    (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true ∨ f.item.kind = CONTENT_CODE ∨ f.item.kind = MEDIA_CODE
    ∨ f.item.kind = COMMENT_CODE ∨ f.item.kind = TAG_CODE
    ∨ f.item.kind = MENU_LINK_CODE ∨ f.item.kind = TILE_CODE
    ∨ f.item.kind = TRANSLATION_CODE ∨ f.item.kind = PROFILE_CODE := by
  cases ha : f.viewer.admin
  · right
    by_cases hk : f.item.kind = CONTENT_CODE
    · exact Or.inl hk
    · by_cases hm : f.item.kind = MEDIA_CODE
      · exact Or.inr (Or.inl hm)
      · by_cases hn : f.item.kind = COMMENT_CODE
        · exact Or.inr (Or.inr (Or.inl hn))
        · by_cases hg : f.item.kind = TAG_CODE
          · exact Or.inr (Or.inr (Or.inr (Or.inl hg)))
          · by_cases hl : f.item.kind = MENU_LINK_CODE
            · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inl hl))))
            · by_cases ht : f.item.kind = TILE_CODE
              · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inl ht)))))
              · by_cases hr : f.item.kind = TRANSLATION_CODE
                · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inl hr))))))
                · by_cases hp : f.item.kind = PROFILE_CODE
                  · exact Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr hp))))))
                  · rw [non_content_denied f ha hk hm hn hg hl ht hr hp] at allowed; cases allowed
  · left; rfl

/-- On a content item the Kind step decides nothing: the rule is the six steps
it was before the Kind step. -/
theorem content_passes_the_kind_step (f : AccessFacts) (content : f.item.kind = CONTENT_CODE) :
    step_kind f = none := step_kind_none.mpr content


/-! ## Theorem 10: the tile rule (BG15 part 13) -/

/-- A tile item is decided by the tile rule alone, for every viewer but the
administrator: no content grant, group, plugin answer or later step reaches
it. -/
theorem tile_decided_by_its_rule (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (tile : f.item.kind = TILE_CODE) :
    decide_item_access f = step_tile f := by
  rw [decide_eq, step_bypass_none.mpr not_admin, step_kind_tile tile]

/-- Outside rendering, a tile item is never visible to a viewer without
`administer site tiles` or `administer site`, the administrator aside: no
content grant (`access content`, `view any content`), plugin answer, group or
authorship opens one, and the same holds for every other operation. -/
theorem tile_visible_only_if (f : AccessFacts) (tile : f.item.kind = TILE_CODE)
    (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true
    ∨ has_permission f.viewer ADMINISTER_SITE_TILES = true
    ∨ has_permission f.viewer ADMINISTER_SITE = true := by
  cases ha : f.viewer.admin
  · right
    rw [tile_decided_by_its_rule f ha tile] at allowed
    exact step_tile_allowed allowed
  · left; rfl

/-- The same, where the request is: outside rendering, a tile item is never
visible to a viewer, the administrator aside, unless the facts name the one
permission that opens its site's tile screens here (`administer site tiles` on a
hosted site's own host, `administer site` elsewhere) and the viewer holds
it. A tile of a site the request is not on names none, and so is nobody's. -/
theorem tile_visible_only_with_the_permission_here (f : AccessFacts)
    (tile : f.item.kind = TILE_CODE) (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true
    ∨ ∃ p, f.item.tile_permission = some p
      ∧ (p = ADMINISTER_SITE_TILES ∨ p = ADMINISTER_SITE)
      ∧ has_permission f.viewer p = true := by
  cases ha : f.viewer.admin
  · right
    rw [tile_decided_by_its_rule f ha tile] at allowed
    exact step_tile_allowed_here allowed
  · left; rfl
/-! ## Theorem 11: the profile rule (BG11 part 14) -/

/-- An account's profile is decided by the profile rule alone, for every viewer
but the administrator: no content grant, group, plugin answer or later step
reaches it. -/
theorem profile_decided_by_its_rule (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (profile : f.item.kind = PROFILE_CODE) :
    decide_item_access f = step_profile f := by
  rw [decide_eq, step_bypass_none.mpr not_admin, step_kind_profile profile]

/-- A profile is visible to a viewer only if they are the administrator, or the
signed in person it is of, or hold `administer users`, or hold `access user
profiles` while the account is active. -/
theorem profile_visible_only_if (f : AccessFacts) (_view : f.operation = "view")
    (profile : f.item.kind = PROFILE_CODE) (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true
    ∨ viewer_is_author f.viewer f.item.author_id = true
    ∨ has_permission f.viewer ADMINISTER_USERS = true
    ∨ (f.item.account_active = true ∧ has_permission f.viewer ACCESS_USER_PROFILES = true) := by
  cases ha : f.viewer.admin
  · right
    rw [profile_decided_by_its_rule f ha profile] at allowed
    rcases step_profile_allowed f allowed with ⟨_, h | h⟩ | ⟨_, h⟩
    · exact Or.inl h
    · exact Or.inr (Or.inl h)
    · exact Or.inr (Or.inr h)
  · left; rfl

/-- A blocked account's profile is closed to every viewer but the administrator,
its own person and a holder of `administer users`. -/
theorem blocked_profile_hidden (f : AccessFacts) (view : f.operation = "view")
    (profile : f.item.kind = PROFILE_CODE) (blocked : f.item.account_active = false)
    (not_admin : f.viewer.admin = false)
    (not_own : viewer_is_author f.viewer f.item.author_id = false)
    (not_administers : has_permission f.viewer ADMINISTER_USERS = false) :
    (decide_item_access f).allowed = false := by
  cases hd : (decide_item_access f).allowed
  · rfl
  · rcases profile_visible_only_if f view profile hd with h | h | h | ⟨h, _⟩ <;> simp_all

/-- A profile is changed and deleted by nobody but the administrator, its own
person and a holder of `administer users`, and by them through `update`, `edit`
and `delete` alone: nobody creates one. -/
theorem profile_changed_only_by (f : AccessFacts) (not_view : f.operation ≠ "view")
    (profile : f.item.kind = PROFILE_CODE) (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true
    ∨ (PROFILE_WRITES.contains f.operation = true
      ∧ (viewer_is_author f.viewer f.item.author_id = true
        ∨ has_permission f.viewer ADMINISTER_USERS = true)) := by
  cases ha : f.viewer.admin
  · right
    rw [profile_decided_by_its_rule f ha profile] at allowed
    rcases step_profile_allowed f allowed with ⟨hv | hw, h⟩ | ⟨hv, _⟩
    · exact absurd hv not_view
    · exact ⟨hw, h⟩
    · exact absurd hv not_view
  · left; rfl

/-- No content grant reaches a profile: the answer reads, of the viewer, who
they are and their two permissions about accounts, and of the item, whose it is
and whether the account is active. Two sets of facts that agree on those are
decided the same, whatever else they hold, whatever the groups and the plugins
answer, and whatever the profile's status. -/
theorem no_other_grant_reaches_a_profile (f f' : AccessFacts)
    (not_admin : f.viewer.admin = false) (not_admin' : f'.viewer.admin = false)
    (profile : f.item.kind = PROFILE_CODE) (profile' : f'.item.kind = PROFILE_CODE)
    (same_operation : f'.operation = f.operation) (same_stage : f'.stage = f.stage)
    (same_authenticated : f'.viewer.authenticated = f.viewer.authenticated)
    (same_person : viewer_is_author f'.viewer f'.item.author_id
      = viewer_is_author f.viewer f.item.author_id)
    (same_account : f'.item.account_active = f.item.account_active)
    (same_administers : has_permission f'.viewer ADMINISTER_USERS
      = has_permission f.viewer ADMINISTER_USERS)
    (same_reads : has_permission f'.viewer ACCESS_USER_PROFILES
      = has_permission f.viewer ACCESS_USER_PROFILES) :
    decide_item_access f' = decide_item_access f := by
  rw [profile_decided_by_its_rule f not_admin profile,
    profile_decided_by_its_rule f' not_admin' profile']
  unfold step_profile
  rw [same_operation, same_stage, same_authenticated, same_person, same_account,
    same_administers, same_reads]


end Trovato.Access

namespace Trovato.Access
open AccessDecision

/-! ## Theorem 9: the tag rule (BG11 part 12) -/

/-- A tag item is decided by the tag rule alone, for every viewer but the
administrator: no content grant, group, `tap_item_access` answer or later step
reaches it. -/
theorem tag_decided_by_its_rule (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (tag : f.item.kind = TAG_CODE) :
    decide_item_access f = step_tag f := by
  rw [decide_eq, step_bypass_none.mpr not_admin, step_kind_tag tag]

/-- No content grant reaches a tag item: two viewers who are not the
administrator, on two tag items that agree on what the tag rule reads (the
operation, the stage, the owner plugin's answer, whether it is published and
owned, and the owner's permission), and who agree on being signed in and on
the category permissions, get the same answer, whatever content permissions
(`view any content`, `edit any content`, `{op} any {type}`), site roles and
group standing they differ in. -/
theorem no_content_grant_reaches_a_tag (f f' : AccessFacts)
    (not_admin : f.viewer.admin = false) (not_admin' : f'.viewer.admin = false)
    (tag : f.item.kind = TAG_CODE) (tag' : f'.item.kind = TAG_CODE)
    (same_operation : f'.operation = f.operation) (same_stage : f'.stage = f.stage)
    (same_plugins : f'.plugins = f.plugins)
    (same_published : f'.item.published = f.item.published)
    (same_owned : f'.item.tag_owned = f.item.tag_owned)
    (same_owner_permission : f'.item.owner_permission = f.item.owner_permission)
    (same_authenticated : f'.viewer.authenticated = f.viewer.authenticated)
    (same_grants : ∀ p ∈ [ADMINISTER_CATEGORIES, CREATE_TERMS, EDIT_TERMS, DELETE_TERMS],
      has_permission f'.viewer p = has_permission f.viewer p) :
    decide_item_access f' = decide_item_access f := by
  rw [tag_decided_by_its_rule f not_admin tag, tag_decided_by_its_rule f' not_admin' tag']
  simp only [List.mem_cons, List.mem_nil_iff, or_false, forall_eq_or_imp, forall_eq] at same_grants
  obtain ⟨h1, h2, h3, h4⟩ := same_grants
  unfold step_tag tag_view tag_write
  rw [same_operation]
  cases hop : term_permission f.operation with
  | none =>
    simp only [same_stage, same_plugins, same_published, same_owned, same_owner_permission,
      same_authenticated, h1]
  | some t =>
    have ht : has_permission f'.viewer t = has_permission f.viewer t := by
      unfold term_permission at hop; split at hop <;> simp_all
    simp only [same_stage, same_plugins, same_published, same_owned, same_owner_permission,
      same_authenticated, h1, ht]

/-- A tag of a site wide category is seen by every viewer while it is
published, whatever they hold, as a tag of `category_tag` is. -/
theorem site_wide_tag_seen_by_anyone (f : AccessFacts) (tag : f.item.kind = TAG_CODE)
    (view : f.operation = "view") (published : f.item.published = true)
    (site_wide : f.item.tag_owned = false) (found : f.stage = .Found "live" .Public) :
    (decide_item_access f).allowed = true := by
  cases ha : f.viewer.admin
  · rw [tag_decided_by_its_rule f ha tag]
    unfold step_tag tag_view
    simp [found, StageFacts.is_missing, stage_is_internal, view, published, site_wide, allow]
  · rw [decide_eq, show step_bypass f = some (allow .Bypass) by simp [step_bypass, ha]]; rfl

/-- A tag of an owned category is seen only with `administer categories`, the
owner's declared permission or the owner plugin's Grant, the administrator
aside. -/
theorem owned_tag_visible_only_if (f : AccessFacts) (view : f.operation = "view")
    (tag : f.item.kind = TAG_CODE) (owned : f.item.tag_owned = true)
    (allowed : (decide_item_access f).allowed = true) :
    f.viewer.admin = true
    ∨ has_permission f.viewer ADMINISTER_CATEGORIES = true
    ∨ f.item.owner_permission = true
    ∨ .Grant ∈ f.plugins := by
  cases ha : f.viewer.admin
  · rw [tag_decided_by_its_rule f ha tag] at allowed
    rcases step_tag_view_allowed view allowed with h | ⟨_, h | h | h⟩ <;> simp_all
  · exact Or.inl rfl

/-- The owner plugin's Deny refuses every write of an owned category's tag to
a viewer without `administer categories`, the administrator aside, whatever
the owner's permission. -/
theorem owner_deny_wins (f : AccessFacts) (not_admin : f.viewer.admin = false)
    (tag : f.item.kind = TAG_CODE) (owned : f.item.tag_owned = true)
    (not_view : f.operation ≠ "view") (deny_in : .Deny ∈ f.plugins)
    (no_administer : has_permission f.viewer ADMINISTER_CATEGORIES = false) :
    (decide_item_access f).allowed = false := by
  rw [tag_decided_by_its_rule f not_admin tag]
  cases h : (step_tag f).allowed
  · rfl
  · obtain ⟨t, _, h | ⟨h, _⟩ | ⟨_, _, h, _⟩⟩ := step_tag_write_allowed not_view h <;> simp_all

end Trovato.Access
