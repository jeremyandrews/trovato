import Trovato.Permissions

/-!
# The item access rule

A model of `decide_item_access` in `crates/kernel/src/access/decide.rs`
(B401), written to be read beside it. Every structure mirrors the Rust
type of the same name field for field, with the same field names, and
every definition mirrors the Rust function of the same name. Where the Rust
reads a list with `iter().any(..)`, the model reads it with `List.any`.

The theorems are in `Trovato/AccessTheorems.lean`; the oracle the
differential test runs (`Main.lean`) calls `decide_item_access` below.
-/

namespace Trovato.Access

/-! ## Constants (`decide.rs`, top of the file) -/

/-- `BYPASS_GROUP_ACCESS`: the site permission that skips group rules. -/
def BYPASS_GROUP_ACCESS : String := "bypass group access"
/-- `ACCESS_CONTENT`: the site permission the published fast path reads. -/
def ACCESS_CONTENT : String := "access content"
/-- `VIEW_OWN_UNPUBLISHED`. -/
def VIEW_OWN_UNPUBLISHED : String := "view own unpublished content"
/-- `CONTENT_CODE` (`crates/kernel/src/content/kind.rs`): the code of the
content kind. Every other kind, a row of the `item_kind` registry or a code
it does not hold, is decided by the Kind step. -/
def CONTENT_CODE : Int := 0
/-- `MEDIA_CODE` (`crates/kernel/src/content/kind.rs`): the code of the media
kind, decided by the media rule (`step_media`, BG15 part 4). -/
def MEDIA_CODE : Int := 5
/-- The media rule's permissions (`crates/kernel/src/access/media.rs`). -/
def ADMINISTER_MEDIA : String := "administer media"
/-- `ACCESS_MEDIA_OVERVIEW`. -/
def ACCESS_MEDIA_OVERVIEW : String := "access media overview"
/-- `CREATE_MEDIA`. -/
def CREATE_MEDIA : String := "create media"
/-- `EDIT_OWN_MEDIA`. -/
def EDIT_OWN_MEDIA : String := "edit own media"
/-- `EDIT_ANY_MEDIA`. -/
def EDIT_ANY_MEDIA : String := "edit any media"
/-- `DELETE_OWN_MEDIA`. -/
def DELETE_OWN_MEDIA : String := "delete own media"
/-- `DELETE_ANY_MEDIA`. -/
def DELETE_ANY_MEDIA : String := "delete any media"
/-- `TILE_CODE` (`crates/kernel/src/content/kind.rs`): the code of the tile
kind, decided by the tile rule (`step_tile`, BG15 part 13). -/
def TILE_CODE : Int := 6
/-- The tile rule's permissions (`crates/kernel/src/access/tile.rs`):
`ADMINISTER_SITE_TILES`, which opens a hosted site's own tile screens. -/
def ADMINISTER_SITE_TILES : String := "administer site tiles"
/-- `ADMINISTER_SITE`, which opens the network's and a single site's tile
screens. -/
def ADMINISTER_SITE : String := "administer site"
/-- `PROFILE_CODE` (`crates/kernel/src/content/kind.rs`): the code of the
profile kind, decided by the profile rule (`step_profile`, BG11 part 14). -/
def PROFILE_CODE : Int := 4
/-- The profile rule's permissions (`crates/kernel/src/access/profile.rs`):
`ACCESS_USER_PROFILES`, which opens other people's profiles. -/
def ACCESS_USER_PROFILES : String := "access user profiles"
/-- `ADMINISTER_USERS`, which administers accounts and so their profiles. -/
def ADMINISTER_USERS : String := "administer users"
/-- `PROFILE_WRITES`: the operations that change or delete a profile. -/
def PROFILE_WRITES : List String := ["update", "edit", "delete"]
/-- `COMMENT_CODE` (`crates/kernel/src/content/kind.rs`): the code of the
comment kind, decided by the comment rule (`step_comment`, BG11 part 8). -/
def COMMENT_CODE : Int := 1
/-- The comment rule's permissions (`crates/kernel/src/access/comment.rs`). -/
def ADMINISTER_COMMENTS : String := "administer comments"
/-- `POST_COMMENTS`. -/
def POST_COMMENTS : String := "post comments"
/-- `EDIT_OWN_COMMENTS`. -/
def EDIT_OWN_COMMENTS : String := "edit own comments"
/-- `DELETE_OWN_COMMENTS`. -/
def DELETE_OWN_COMMENTS : String := "delete own comments"
/-- `EDIT_ANY_COMMENT`. -/
def EDIT_ANY_COMMENT : String := "edit any comment"
/-- `DELETE_ANY_COMMENT`. -/
def DELETE_ANY_COMMENT : String := "delete any comment"
/-- `TAG_CODE` (`crates/kernel/src/content/kind.rs`): the code of the tag kind,
decided by the tag rule (`step_tag`, BG11 part 12). -/
def TAG_CODE : Int := 2
/-- The tag rule's permissions (`crates/kernel/src/access/tag.rs`). -/
def ADMINISTER_CATEGORIES : String := "administer categories"
/-- `CREATE_TERMS`. -/
def CREATE_TERMS : String := "create category terms"
/-- `EDIT_TERMS`. -/
def EDIT_TERMS : String := "edit category terms"
/-- `DELETE_TERMS`. -/
def DELETE_TERMS : String := "delete category terms"
/-- `MENU_LINK_CODE` (`crates/kernel/src/content/kind.rs`): the code of the menu
link kind, decided by the menu link rule (`step_link`, BG15 part 18). -/
def MENU_LINK_CODE : Int := 7
/-- `LINK_WRITES` (`crates/kernel/src/access/menu_link.rs`). -/
def LINK_WRITES : List String := ["create", "edit", "update", "delete"]
/-- `TRANSLATION_CODE` (`crates/kernel/src/content/kind.rs`): the code of the
translation kind, decided by the translation rule (`step_translation`, BG167). -/
def TRANSLATION_CODE : Int := 8
/-- `TRANSLATE_CONTENT` (`crates/kernel/src/access/translation.rs`). -/
def TRANSLATE_CONTENT : String := "translate content"
/-- `TRANSLATION_WRITES` (`crates/kernel/src/access/translation.rs`). -/
def TRANSLATION_WRITES : List String := ["create", "edit", "update"]
/-- `ANONYMOUS_ROLE`: the site role every anonymous visitor holds. -/
def ANONYMOUS_ROLE : String := "anonymous"
/-- `AUTHENTICATED_ROLE`: the site role every signed in user holds. -/
def AUTHENTICATED_ROLE : String := "authenticated"

/-! ## Facts (`AccessFacts` and the types it holds)

A `Uuid` is modeled by its canonical string: the rule only compares two
of them for equality. -/

/-- `ViewerFacts`. -/
structure ViewerFacts where
  id : String
  authenticated : Bool
  admin : Bool
  background : Bool
  permissions : List String
  site_roles : List String
  deriving Repr, Inhabited

/-- `ViewerFacts::is_author`: the one ownership check. Only a signed in person
(authenticated, and not the background principal) is ever the author of an
item: the anonymous visitor and the `system` account never are. -/
def viewer_is_author (viewer : ViewerFacts) (author : String) : Bool :=
  viewer.authenticated && !viewer.background && viewer.id == author

/-- `OriginalFacts`: what the viewer may do with the item a translation is of,
as the item check answers it, and whether that item is content. -/
structure OriginalFacts where
  content : Bool
  viewable : Bool
  editable : Bool
  deletable : Bool
  deriving Repr, DecidableEq, Inhabited

/-- `ItemFacts`. `kind` is the item's kind code (`item.kind`, an `i16` in
Rust); serde reads a missing one as content, and so does the decoder.
`used_by_viewable`: an item the viewer may view uses this one, read by the
media rule alone; serde reads a missing one as false, and so does the decoder.
`host_viewable`: the viewer may view the item a comment is on, read by the
comment rule alone, with the same default. `tag_owned`: the tag's category
is owned by a plugin's owner, and `owner_permission`: the viewer holds the
permission that owner declares, both read by the tag rule alone, with the same
default. `menu_permission`: the permission that changes the menus of the site a
menu link is on, none for a link of a site the request is not on;
`target_viewable`: the viewer may follow the link. Both are read by the menu
link rule alone, and a missing one reads as none and false.
`original`: the facts about the item a translation is of, read by the
translation rule alone; none when it could not be read, and a missing one reads
as none.
`tile_permission`: the permission that opens the tile screens of the site a
tile is on where the request is, none for a tile of a site the request is not
on. Read by the tile rule alone; a missing one reads as none.
`account_active`: the account a profile is of is active, read by the profile
rule alone; a missing one reads as false. -/
structure ItemFacts where
  id : String
  item_type : String
  author_id : String
  published : Bool
  kind : Int := CONTENT_CODE
  used_by_viewable : Bool := false
  host_viewable : Bool := false
  tag_owned : Bool := false
  owner_permission : Bool := false
  menu_permission : Option String := none
  target_viewable : Bool := false
  original : Option OriginalFacts := none
  tile_permission : Option String := none
  account_active : Bool := false
  deriving Repr, Inhabited

/-- `StageVisibilityFact`. -/
inductive StageVisibilityFact where
  | Public | Accessible | Internal
  deriving Repr, DecidableEq, Inhabited

/-- `StageFacts`. -/
inductive StageFacts where
  | Missing
  | OfAnotherSite
  | Found (machine_name : String) (visibility : StageVisibilityFact)
  deriving Repr, Inhabited

/-- `RoleScope` (`crates/kernel/src/group/types.rs`). -/
inductive RoleScope where
  | Outsider | Insider | Individual
  deriving Repr, DecidableEq, Inhabited

/-- `GroupRoleFacts`. -/
structure GroupRoleFacts where
  name : String
  scope : RoleScope
  site_roles : List String
  admin : Bool
  permissions : List String
  deriving Repr, Inhabited

/-- `GroupTypeFacts`. (`private` is a Lean keyword, hence `«private»`.) -/
structure GroupTypeFacts where
  machine_name : String
  «private» : Bool
  governs : List String
  roles : List GroupRoleFacts
  deriving Repr, Inhabited

/-- `Membership`. -/
inductive Membership where
  | NotMember | Pending | Invited | Active
  deriving Repr, DecidableEq, Inhabited

/-- `Standing`. -/
structure Standing where
  membership : Membership
  roles : List String
  deriving Repr, Inhabited

/-- `GroupStanding`. -/
structure GroupStanding where
  group_type : GroupTypeFacts
  standing : Standing
  deriving Repr, Inhabited

/-- `GroupAccessFacts`. -/
inductive GroupAccessFacts where
  | Unreadable
  | Read (own_type : Option GroupTypeFacts) (own_standing : Standing)
      (listed_as_content : Bool) (groups : List GroupStanding)
  deriving Repr, Inhabited

/-- `GroupAccessFacts::none()`: no group says anything. -/
def GroupAccessFacts.none : GroupAccessFacts :=
  .Read Option.none ⟨.NotMember, []⟩ false []

/-- `PluginVerdict`. A plain `Grant` reaches only a published item;
`GrantUnpublished` reaches any (B411). -/
inductive PluginVerdict where
  | Grant | GrantUnpublished | Deny | Neutral
  deriving Repr, DecidableEq, Inhabited

/-- `AccessFacts`: everything the rule reads. -/
structure AccessFacts where
  operation : String
  viewer : ViewerFacts
  item : ItemFacts
  stage : StageFacts
  groups : GroupAccessFacts
  plugins : List PluginVerdict
  deriving Repr, Inhabited

/-! ## The answer (`AccessStep`, `AccessDecision`, `GroupDecision`) -/

/-- `AccessStep`: the step that decided. -/
inductive AccessStep where
  | Bypass
  | KindDeny
  | StageMissing
  | InternalStageAnonymous
  | GroupUnreadable
  | GroupAllow
  | GroupDeny
  | PublishedFastPath
  | PluginDeny
  | PluginGrant
  | RoleAny
  | RoleOwn
  | RoleOwnUnpublished
  | NoGrant
  | MediaAdminister
  | MediaAny
  | MediaOwn
  | MediaUsedBy
  | MediaCreate
  | MediaDeny
  | CommentPublished
  | CommentOwn
  | CommentAdminister
  | CommentAny
  | CommentCreate
  | CommentPluginGrant
  | CommentPluginDeny
  | CommentDeny
  | TagSiteWide
  | TagAdminister
  | TagTermPermission
  | TagOwnerPermission
  | TagOwnerGrant
  | TagOwnerDeny
  | TagDeny
  | LinkAdminister
  | LinkFollow
  | LinkDeny
  | TileAdminister
  | TileDeny
  | TranslationPublished
  | TranslationEdit
  | TranslationTranslate
  | TranslationDelete
  | TranslationDeny
  | ProfileOwn
  | ProfileAdminister
  | ProfileView
  | ProfileDeny
  deriving Repr, DecidableEq, Inhabited

/-- `AccessDecision`. -/
structure AccessDecision where
  allowed : Bool
  step : AccessStep
  deriving Repr, DecidableEq, Inhabited

/-- `AccessDecision::allow`. -/
def AccessDecision.allow (step : AccessStep) : AccessDecision := ⟨true, step⟩
/-- `AccessDecision::deny`. -/
def AccessDecision.deny (step : AccessStep) : AccessDecision := ⟨false, step⟩

/-- `GroupDecision`. -/
inductive GroupDecision where
  | Ungoverned | Allow | Deny
  deriving Repr, DecidableEq, Inhabited

open AccessDecision

/-! ## Small readers -/

/-- `has_permission`: the raw set test. -/
def has_permission (viewer : ViewerFacts) (permission : String) : Bool :=
  viewer.permissions.contains permission

/-- `stage_is_internal`. -/
def stage_is_internal : StageFacts → Bool
  | .Found _ .Internal => true
  | _ => false

/-- `normalize_operation` (`crates/kernel/src/group/types.rs`). -/
def normalize_operation : String → Option String
  | "view" => some "view"
  | "update" => some "update"
  | "edit" => some "update"
  | "delete" => some "delete"
  | _ => Option.none

/-! ## Groups -/

/-- `implied_site_role`. -/
def implied_site_role (viewer : ViewerFacts) : String :=
  if viewer.authenticated then AUTHENTICATED_ROLE else ANONYMOUS_ROLE

/-- `holds_site_role`. A viewer who is not signed in holds `anonymous`
and nothing else, whatever roles their facts list. -/
def holds_site_role (viewer : ViewerFacts) (name : String) : Bool :=
  name == implied_site_role viewer || (viewer.authenticated && viewer.site_roles.contains name)

/-- `role_grants`. -/
def role_grants (role : GroupRoleFacts) (permission : String) : Bool :=
  role.admin || role.permissions.contains permission

/-- `mapped_has`. -/
def mapped_has (t : GroupTypeFacts) (viewer : ViewerFacts) (scope : RoleScope)
    (permission : String) : Bool :=
  t.roles.any fun r =>
    r.scope == scope && r.site_roles.any (holds_site_role viewer) && role_grants r permission

/-- `anonymous_floor_has` (B485a): the type is not private and an outsider
role mapped from `anonymous` grants the permission. Every viewer holds
it, whatever their standing. -/
def anonymous_floor_has (t : GroupTypeFacts) (permission : String) : Bool :=
  !t.«private» &&
    t.roles.any fun r =>
      r.scope == .Outsider && r.site_roles.any (· == ANONYMOUS_ROLE) && role_grants r permission

/-- `outsider_has`: a mapped outsider role or the anonymous floor; nothing at
all in a private type. -/
def outsider_has (t : GroupTypeFacts) (viewer : ViewerFacts) (permission : String) : Bool :=
  !t.«private» &&
    (mapped_has t viewer .Outsider permission || anonymous_floor_has t permission)

/-- `insider_has`. -/
def insider_has (t : GroupTypeFacts) (viewer : ViewerFacts) (permission : String) : Bool :=
  mapped_has t viewer .Insider permission

/-- `active_member_has`: an insider role or the anonymous floor. -/
def active_member_has (t : GroupTypeFacts) (viewer : ViewerFacts) (permission : String) : Bool :=
  insider_has t viewer permission || anonymous_floor_has t permission

/-- The individual role named `name`, as `scope_has` finds it: the first of
the type's roles with that name, granting only if it is an individual role. -/
def individual_grants (t : GroupTypeFacts) (permission : String) (name : String) : Bool :=
  match t.roles.find? (fun r => r.name == name) with
  | some r => r.scope == .Individual && role_grants r permission
  | none => false

/-- `scope_has`: an active member holds `active_member_has` and their
individual roles; anyone else holds `outsider_has`. Both include the
anonymous floor. -/
def scope_has (t : GroupTypeFacts) (viewer : ViewerFacts) (standing : Standing)
    (permission : String) : Bool :=
  if standing.membership != .Active then
    outsider_has t viewer permission
  else
    active_member_has t viewer permission || standing.roles.any (individual_grants t permission)

/-- `Cond`. -/
inductive Cond where
  | Published | Unpublished | Own
  deriving Repr, DecidableEq

/-- `Clause`. -/
structure Clause where
  conds : List Cond
  permission : String

/-- `content_clauses`. -/
def content_clauses : String → List Clause
  | "view" => [⟨[.Published], "view content"⟩,
               ⟨[.Unpublished], "view unpublished content"⟩,
               ⟨[.Unpublished, .Own], "view own unpublished content"⟩]
  | "update" => [⟨[], "update any content"⟩, ⟨[.Own], "update own content"⟩]
  | "delete" => [⟨[], "delete any content"⟩, ⟨[.Own], "delete own content"⟩]
  | _ => []

/-- `group_clauses`. -/
def group_clauses : String → List Clause
  | "view" => [⟨[.Published], "view group"⟩, ⟨[.Unpublished], "view unpublished group"⟩]
  | "update" => [⟨[], "update group"⟩]
  | "delete" => [⟨[], "delete group"⟩]
  | _ => []

/-- `meets`. The anonymous visitor and the background principal are nobody's author. -/
def meets (facts : AccessFacts) : Cond → Bool
  | .Published => facts.item.published
  | .Unpublished => !facts.item.published
  | .Own => viewer_is_author facts.viewer facts.item.author_id

/-- `allowed_by`. -/
def allowed_by (facts : AccessFacts) (t : GroupTypeFacts) (standing : Standing)
    (clauses : List Clause) : Bool :=
  clauses.any fun c =>
    c.conds.all (meets facts) && scope_has t facts.viewer standing c.permission

/-- `governs`. -/
def governs (t : GroupTypeFacts) (op : String) : Bool :=
  t.governs.contains op

/-- `verdict`. -/
def verdict (allowed : Bool) : GroupDecision :=
  if allowed then .Allow else .Deny

/-- `bypasses_groups`. -/
def bypasses_groups (viewer : ViewerFacts) : Bool :=
  viewer.admin || has_permission viewer BYPASS_GROUP_ACCESS

/-- `exempt`: an exemption from group rules drops a Deny and keeps an Allow. -/
def exempt (exempted : Bool) (d : GroupDecision) : GroupDecision :=
  if exempted && d == .Deny then .Ungoverned else d

/-- `combine`: any Deny denies; otherwise any Allow allows. -/
def combine : GroupDecision → GroupDecision → GroupDecision
  | .Deny, _ => .Deny
  | _, .Deny => .Deny
  | .Allow, _ => .Allow
  | _, .Allow => .Allow
  | .Ungoverned, .Ungoverned => .Ungoverned

/-- `enclosing_decision`. The Rust loop over the governing groups returns
Allow at the first that grants; past the loop it is Deny when any governed. -/
def enclosing_decision (facts : AccessFacts) (groups : List GroupStanding) (op : String) :
    GroupDecision :=
  let governing := groups.filter fun g => governs g.group_type op
  if governing.any (fun g => allowed_by facts g.group_type g.standing (content_clauses op))
  then .Allow
  else if governing.isEmpty then .Ungoverned
  else .Deny

/-- `own_decision`: a group item by its own type's group clauses. -/
def own_decision (facts : AccessFacts) (t : GroupTypeFacts) (own_standing : Standing)
    (op : String) : GroupDecision :=
  if !governs t op then .Ungoverned
  else verdict (allowed_by facts t own_standing (group_clauses op))

/-- `governed_decision`: what group rules say, for a viewer no exemption
reaches. -/
def governed_decision (facts : AccessFacts) : GroupDecision :=
  match facts.groups with
  | .Unreadable => .Deny
  | .Read own_type own_standing listed_as_content groups =>
    match normalize_operation facts.operation with
    | none => .Ungoverned
    | some op =>
      match own_type with
      | some t =>
        if !listed_as_content then own_decision facts t own_standing op
        else combine (own_decision facts t own_standing op)
          (exempt (own_standing.membership == .Active) (enclosing_decision facts groups op))
      | none =>
        if !listed_as_content then .Ungoverned
        else enclosing_decision facts groups op

/-- `group_decision`. -/
def group_decision (facts : AccessFacts) : GroupDecision :=
  if facts.viewer.admin then .Ungoverned
  else exempt (has_permission facts.viewer BYPASS_GROUP_ACCESS) (governed_decision facts)

/-! ## Role grants (`RolePattern`, `RoleGrant`, `ROLE_GRANTS`) -/

/-- `RolePattern`. -/
inductive RolePattern where
  | AnyContent | AnyType | TypeContent | OwnContent | OwnType
  deriving Repr, DecidableEq

/-- `RoleGrant`. -/
structure RoleGrant where
  pattern : RolePattern
  own : Bool

/-- `RoleGrant::permission`. -/
def RoleGrant.permission (g : RoleGrant) (op item_type : String) : String :=
  match g.pattern with
  | .AnyContent => op ++ " any content"
  | .AnyType => op ++ " any " ++ item_type
  | .TypeContent => op ++ " " ++ item_type ++ " content"
  | .OwnContent => op ++ " own content"
  | .OwnType => op ++ " own " ++ item_type

/-- `ROLE_GRANTS`, in the order they are read. -/
def ROLE_GRANTS : List RoleGrant :=
  [⟨.AnyContent, false⟩, ⟨.AnyType, false⟩, ⟨.TypeContent, false⟩,
   ⟨.OwnContent, true⟩, ⟨.OwnType, true⟩]

/-! ## The steps -/

/-- `step_bypass`: step 1. -/
def step_bypass (facts : AccessFacts) : Option AccessDecision :=
  if facts.viewer.admin then some (allow .Bypass) else none

/-- `StageFacts::is_missing` (`crates/kernel/src/access/decide.rs`): the stage could
not be found, or is another site's than the item's. -/
def StageFacts.is_missing : StageFacts → Bool
  | .Missing => true
  | .OfAnotherSite => true
  | .Found .. => false

/-- `StageFacts::is_live` (`crates/kernel/src/access/decide.rs`): the Live stage,
by its machine name, which no other stage has. -/
def StageFacts.is_live : StageFacts → Bool
  | .Missing => false
  | .OfAnotherSite => false
  | .Found name _ => name == "live"

/-- The update and delete branches of `step_media`: `administer media`, the
operation's any permission, or its own permission for the signed in author. -/
def media_write (facts : AccessFacts) (any own_permission : String) : AccessDecision :=
  if has_permission facts.viewer ADMINISTER_MEDIA then allow .MediaAdminister
  else if has_permission facts.viewer any then allow .MediaAny
  else if viewer_is_author facts.viewer facts.item.author_id
      && has_permission facts.viewer own_permission then allow .MediaOwn
  else deny .MediaDeny

/-- The view branch of `step_media`: `administer media`; `access media
overview` or `edit any media`, which see every media item; the signed in
author; or an item using it that the viewer may view. -/
def media_view (facts : AccessFacts) : AccessDecision :=
  if has_permission facts.viewer ADMINISTER_MEDIA then allow .MediaAdminister
  else if has_permission facts.viewer ACCESS_MEDIA_OVERVIEW then allow .MediaAny
  else if has_permission facts.viewer EDIT_ANY_MEDIA then allow .MediaAny
  else if viewer_is_author facts.viewer facts.item.author_id then allow .MediaOwn
  else if facts.item.used_by_viewable then allow .MediaUsedBy
  else deny .MediaDeny

/-- The create branch of `step_media`. -/
def media_create (facts : AccessFacts) : AccessDecision :=
  if has_permission facts.viewer ADMINISTER_MEDIA then allow .MediaAdminister
  else if has_permission facts.viewer CREATE_MEDIA then allow .MediaCreate
  else deny .MediaDeny

/-- `step_media` past the stage: the operation's branch. -/
def media_op (facts : AccessFacts) : AccessDecision :=
  match facts.operation with
  | "view" => media_view facts
  | "create" => media_create facts
  | "update" => media_write facts EDIT_ANY_MEDIA EDIT_OWN_MEDIA
  | "edit" => media_write facts EDIT_ANY_MEDIA EDIT_OWN_MEDIA
  | "delete" => media_write facts DELETE_ANY_MEDIA DELETE_OWN_MEDIA
  | _ => deny .MediaDeny

/-- `step_media` (`crates/kernel/src/access/media.rs`): the media rule, which
decides a media item in place of the Kind step's deny (BG15 part 4). The stage
step holds first, as for content; then the operation's branch. -/
def step_media (facts : AccessFacts) : AccessDecision :=
  if facts.stage.is_missing || (stage_is_internal facts.stage && !facts.viewer.authenticated) then
    deny .MediaDeny
  else media_op facts

/-- The view branch of `step_comment`: the viewer must be able to view the item
the comment is on; then a published comment is seen, and an unpublished one by
its signed in author or with `administer comments`. No plugin is asked. -/
def comment_view (facts : AccessFacts) : AccessDecision :=
  if !facts.item.host_viewable then deny .CommentDeny
  else if facts.item.published then allow .CommentPublished
  else if viewer_is_author facts.viewer facts.item.author_id then allow .CommentOwn
  else if has_permission facts.viewer ADMINISTER_COMMENTS then allow .CommentAdminister
  else deny .CommentDeny

/-- The update and delete branches of `step_comment`: the operation's own
permission for the signed in author, `administer comments`, or the
operation's any permission. -/
def comment_write (facts : AccessFacts) (own_permission any : String) : AccessDecision :=
  if viewer_is_author facts.viewer facts.item.author_id
      && has_permission facts.viewer own_permission then allow .CommentOwn
  else if has_permission facts.viewer ADMINISTER_COMMENTS then allow .CommentAdminister
  else if has_permission facts.viewer any then allow .CommentAny
  else deny .CommentDeny

/-- The create branch of `step_comment`. -/
def comment_create (facts : AccessFacts) : AccessDecision :=
  if has_permission facts.viewer POST_COMMENTS then allow .CommentCreate
  else deny .CommentDeny

/-- `step_comment` past the stage and the plugins: the operation's branch. -/
def comment_op (facts : AccessFacts) : AccessDecision :=
  match facts.operation with
  | "create" => comment_create facts
  | "update" => comment_write facts EDIT_OWN_COMMENTS EDIT_ANY_COMMENT
  | "edit" => comment_write facts EDIT_OWN_COMMENTS EDIT_ANY_COMMENT
  | "delete" => comment_write facts DELETE_OWN_COMMENTS DELETE_ANY_COMMENT
  | _ => deny .CommentDeny

/-- `step_comment` (`crates/kernel/src/access/comment.rs`): the comment rule,
which decides a comment in place of the Kind step's deny (BG11 part 8). The
stage step holds first, as for content. A view is then `comment_view`; for any
other operation a plugin's Deny (`tap_comment_access`) denies, a plugin's
Grant allows, and else the operation's branch decides. `GrantUnpublished`
counts for nothing. -/
def step_comment (facts : AccessFacts) : AccessDecision :=
  if facts.stage.is_missing || (stage_is_internal facts.stage && !facts.viewer.authenticated) then
    deny .CommentDeny
  else if facts.operation == "view" then comment_view facts
  else if facts.plugins.contains .Deny then deny .CommentPluginDeny
  else if facts.plugins.contains .Grant then allow .CommentPluginGrant
  else comment_op facts

/-- `term_permission`: the term permission of an operation on a site wide
category, if it has one. -/
def term_permission : String → Option String
  | "create" => some CREATE_TERMS
  | "update" => some EDIT_TERMS
  | "edit" => some EDIT_TERMS
  | "delete" => some DELETE_TERMS
  | _ => Option.none

/-- The view branch of `step_tag`: an unpublished tag is seen with `administer
categories` alone; a published tag of a site wide category by anyone; one of
an owned category with `administer categories`, the owner's declared
permission, or the owner plugin's Grant. -/
def tag_view (facts : AccessFacts) : AccessDecision :=
  if !facts.item.published then
    if has_permission facts.viewer ADMINISTER_CATEGORIES then allow .TagAdminister
    else deny .TagDeny
  else if !facts.item.tag_owned then allow .TagSiteWide
  else if has_permission facts.viewer ADMINISTER_CATEGORIES then allow .TagAdminister
  else if facts.item.owner_permission then allow .TagOwnerPermission
  else if facts.plugins.contains .Grant then allow .TagOwnerGrant
  else deny .TagDeny

/-- The create, update and delete branches of `step_tag`, past `administer
categories`: on a site wide category the operation's term permission `term`;
on an owned one, never the anonymous visitor, then the owner plugin's Deny,
its Grant, and the owner's declared permission. -/
def tag_write (facts : AccessFacts) (term : String) : AccessDecision :=
  if !facts.item.tag_owned then
    if has_permission facts.viewer term then allow .TagTermPermission else deny .TagDeny
  else if !facts.viewer.authenticated then deny .TagDeny
  else if facts.plugins.contains .Deny then deny .TagOwnerDeny
  else if facts.plugins.contains .Grant then allow .TagOwnerGrant
  else if facts.item.owner_permission then allow .TagOwnerPermission
  else deny .TagDeny

/-- `step_tag` (`crates/kernel/src/access/tag.rs`): the tag rule, which decides
a tag item in place of the Kind step's deny (BG11 part 12). The stage step
holds first, as for content. A view is then `tag_view`; an operation with a
term permission is `administer categories` or `tag_write`; any other is
denied. -/
def step_tag (facts : AccessFacts) : AccessDecision :=
  if facts.stage.is_missing || (stage_is_internal facts.stage && !facts.viewer.authenticated) then
    deny .TagDeny
  else if facts.operation == "view" then tag_view facts
  else match term_permission facts.operation with
    | Option.none => deny .TagDeny
    | some term =>
      if has_permission facts.viewer ADMINISTER_CATEGORIES then allow .TagAdminister
      else tag_write facts term

/-- `step_link` (`crates/kernel/src/access/menu_link.rs`): the menu link rule,
which decides a menu link in place of the Kind step's deny (BG15 part 18). The
stage step holds first, as for content. Then only a view and the writes of
`LINK_WRITES` are known operations; a link that names no permission, one of a
site the request is not on, is nobody's; the holder of the permission it names
may do any of them; and a published link on Live is seen by who may follow it. -/
def step_link (facts : AccessFacts) : AccessDecision :=
  if facts.stage.is_missing || (stage_is_internal facts.stage && !facts.viewer.authenticated) then
    deny .LinkDeny
  else if !(facts.operation == "view") && !LINK_WRITES.contains facts.operation then
    deny .LinkDeny
  else
    match facts.item.menu_permission with
    | none => deny .LinkDeny
    | some permission =>
      if has_permission facts.viewer permission then allow .LinkAdminister
      else if facts.operation == "view" && facts.item.published && facts.item.target_viewable
          && facts.stage.is_live
      then allow .LinkFollow
      else deny .LinkDeny


/-- `manages_tiles_here`, as `step_tile` reads it: the facts name the
permission that opens the item's site's tile screens where the request is,
one of `MANAGE_TILES` (`ADMINISTER_SITE_TILES` on a hosted site's own host,
`ADMINISTER_SITE` elsewhere), and the viewer holds it. None named, for a
tile of a site the request is not on, opens it to nobody. -/
def manages_tiles (facts : AccessFacts) : Bool :=
  match facts.item.tile_permission with
  | some p => (p == ADMINISTER_SITE_TILES || p == ADMINISTER_SITE) && has_permission facts.viewer p
  | none => false

/-- Whether an operation is one the tile rule can allow. -/
def tile_operation (op : String) : Bool :=
  op == "view" || op == "create" || op == "update" || op == "edit" || op == "delete"

/-- `step_tile` (`crates/kernel/src/access/tile.rs`): the tile rule outside
rendering, which decides a tile item in place of the Kind step's deny (BG15
part 13). The stage step holds first, as for content; then the permission
that opens the site's tile screens here (`manages_tiles`) allows view,
create, update, edit and delete, and nothing else allows anything. -/
def step_tile (facts : AccessFacts) : AccessDecision :=
  if facts.stage.is_missing || (stage_is_internal facts.stage && !facts.viewer.authenticated) then
    deny .TileDeny
  else if tile_operation facts.operation && manages_tiles facts then
    allow .TileAdminister
  else deny .TileDeny

/-- `translation_write` (`crates/kernel/src/access/translation.rs`): whoever may
edit the original may translate it, and content is also translated by who may
view it and holds `translate content`. -/
def translation_write (viewer : ViewerFacts) (original : OriginalFacts) : AccessDecision :=
  if original.editable then allow .TranslationEdit
  else if original.content && original.viewable && has_permission viewer TRANSLATE_CONTENT
  then allow .TranslationTranslate
  else deny .TranslationDeny

/-- `step_translation` (`crates/kernel/src/access/translation.rs`): the
translation rule, which decides a translation in place of the Kind step's deny
(BG167). The stage step holds first, as for content. A translation whose
original could not be read is nobody's. A published one is seen by who may view
the original, and one that is not by who may translate it, who also writes it;
it is deleted by who may delete the original. -/
def step_translation (facts : AccessFacts) : AccessDecision :=
  if facts.stage.is_missing || (stage_is_internal facts.stage && !facts.viewer.authenticated) then
    deny .TranslationDeny
  else
    match facts.item.original with
    | none => deny .TranslationDeny
    | some original =>
      if facts.operation == "view" && facts.item.published && original.viewable then
        allow .TranslationPublished
      else if facts.operation == "view" || TRANSLATION_WRITES.contains facts.operation then
        translation_write facts.viewer original
      else if facts.operation == "delete" && original.deletable then allow .TranslationDelete
      else deny .TranslationDeny

/-- `step_profile` (`crates/kernel/src/access/profile.rs`): the profile rule,
which decides an account's profile in place of the Kind step's deny (BG11 part
14). The stage step holds first, as for content. Then only a view and the
writes of `PROFILE_WRITES` are known operations; the person it is of and the
holder of `administer users` may do any of them; and an active account's is
seen by the holder of `access user profiles`. -/
def step_profile (facts : AccessFacts) : AccessDecision :=
  if facts.stage.is_missing || (stage_is_internal facts.stage && !facts.viewer.authenticated) then
    deny .ProfileDeny
  else if !(facts.operation == "view") && !PROFILE_WRITES.contains facts.operation then
    deny .ProfileDeny
  else if viewer_is_author facts.viewer facts.item.author_id then allow .ProfileOwn
  else if has_permission facts.viewer ADMINISTER_USERS then allow .ProfileAdminister
  else if facts.operation == "view" && facts.item.account_active
      && has_permission facts.viewer ACCESS_USER_PROFILES then allow .ProfileView
  else deny .ProfileDeny

/-- `step_kind`: the Kind step, right after step 1. An item of any kind but
content is decided by its kind's rule alone: a media item by `step_media`, a
comment by `step_comment`, a tag by `step_tag`, a menu link by `step_link`, a
tile by `step_tile`, a translation by `step_translation`, a profile by
`step_profile`; no other kind has a rule yet, so each is denied, and no later
step sees it. -/
def step_kind (facts : AccessFacts) : Option AccessDecision :=
  if facts.item.kind = CONTENT_CODE then none
  else if facts.item.kind = MEDIA_CODE then some (step_media facts)
  else if facts.item.kind = COMMENT_CODE then some (step_comment facts)
  else if facts.item.kind = TAG_CODE then some (step_tag facts)
  else if facts.item.kind = MENU_LINK_CODE then some (step_link facts)
  else if facts.item.kind = TILE_CODE then some (step_tile facts)
  else if facts.item.kind = TRANSLATION_CODE then some (step_translation facts)
  else if facts.item.kind = PROFILE_CODE then some (step_profile facts)
  else some (deny .KindDeny)

/-- `step_stage`: step 2. -/
def step_stage (facts : AccessFacts) : Option AccessDecision :=
  match facts.stage with
  | .Missing => some (deny .StageMissing)
  | .OfAnotherSite => some (deny .StageMissing)
  | .Found _ visibility =>
    if visibility == .Internal && !facts.viewer.authenticated
    then some (deny .InternalStageAnonymous) else none

/-- Whether the group facts could not be read (`matches!(.., Unreadable)`). -/
def GroupAccessFacts.is_unreadable : GroupAccessFacts → Bool
  | .Unreadable => true
  | .Read .. => false

/-- `step_groups`: step 3. -/
def step_groups (facts : AccessFacts) : Option AccessDecision :=
  if facts.groups.is_unreadable && !bypasses_groups facts.viewer then
    some (deny .GroupUnreadable)
  else
    match group_decision facts with
    | .Ungoverned => none
    | .Allow => some (allow .GroupAllow)
    | .Deny => some (deny .GroupDeny)

/-- `step_published`: step 4. -/
def step_published (facts : AccessFacts) : Option AccessDecision :=
  if facts.operation == "view" && !stage_is_internal facts.stage && facts.item.published
     && has_permission facts.viewer ACCESS_CONTENT
  then some (allow .PublishedFastPath) else none

/-- `plugin_grant_counts`. -/
def plugin_grant_counts (facts : AccessFacts) : Bool :=
  facts.operation == "view" || facts.viewer.authenticated

/-- `grant_reaches_item`: the explicit unpublished grant always, a plain
Grant only on a published item. -/
def grant_reaches_item (facts : AccessFacts) : PluginVerdict → Bool
  | .GrantUnpublished => true
  | .Grant => facts.item.published
  | .Deny | .Neutral => false

/-- `step_plugins`: step 5. -/
def step_plugins (facts : AccessFacts) : Option AccessDecision :=
  if facts.plugins.contains .Deny then some (deny .PluginDeny)
  else if facts.plugins.any (grant_reaches_item facts) && plugin_grant_counts facts
  then some (allow .PluginGrant)
  else none

/-- `step_roles`: step 6. -/
def step_roles (facts : AccessFacts) : AccessDecision :=
  let op := facts.operation
  let held := fun (g : RoleGrant) => has_permission facts.viewer (g.permission op facts.item.item_type)
  if (ROLE_GRANTS.filter (!·.own)).any held then allow .RoleAny
  else if viewer_is_author facts.viewer facts.item.author_id then
    if (ROLE_GRANTS.filter (·.own)).any held then allow .RoleOwn
    else if op == "view" && facts.viewer.authenticated && !facts.item.published
        && has_permission facts.viewer VIEW_OWN_UNPUBLISHED
    then allow .RoleOwnUnpublished
    else deny .NoGrant
  else deny .NoGrant

/-! ## The rule -/

/-- `decide_item_access`: the first step that decides is the answer. -/
def decide_item_access (facts : AccessFacts) : AccessDecision :=
  (step_bypass facts <|> step_kind facts <|> step_stage facts <|> step_groups facts
    <|> step_published facts <|> step_plugins facts).getD (step_roles facts)

/-! ## The viewer a principal is (`ViewerFacts::of` after `effective_rights`)

The Rust builds the viewer from the request's `UserContext`, whose
permissions `effective_rights` (`auth_scope.rs`, B419c) has narrowed to the
token's scope and whose administrator flag it has dropped for a token
without `full`. The model takes the principal instead and asks the
permission model (`Trovato/Permissions.lean`) for each of those facts: the
permissions are the principal's role grants that `may` allows
(`heldPermissions`, equal to `effective_permissions`), the administrator
flag is the one bypass, `bypassesAccess`. Only the account id and the
role names group rules read come from the facts. -/

open Trovato.Permissions in
/-- `ViewerFacts::of` for the principal `p` under the site's role grants `g`;
`v` gives the account id and the site role names. -/
def viewer_of (p : Principal) (g : RoleGrants) (v : ViewerFacts) : ViewerFacts :=
  { v with
    authenticated := match p.kind with
      | .Anonymous => false
      | _ => true
    admin := p.bypassesAccess
    background := p.isBackground
    permissions := heldPermissions p g }

open Trovato.Permissions in
/-- The facts with the viewer the principal `p` is. -/
def AccessFacts.for_principal (facts : AccessFacts) (p : Principal) (g : RoleGrants) :
    AccessFacts :=
  { facts with viewer := viewer_of p g facts.viewer }

open Trovato.Permissions in
/-- `decide`: the rule for a principal. It asks the permission model for what
the principal holds and decides with `decide_item_access`, so every theorem
about `decide_item_access` holds of it. -/
def decide (p : Principal) (g : RoleGrants) (facts : AccessFacts) : AccessDecision :=
  decide_item_access (facts.for_principal p g)

end Trovato.Access
