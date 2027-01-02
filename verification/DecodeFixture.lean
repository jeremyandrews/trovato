import Trovato.Json

/-! Inspect serde fixtures through Lean projections before invoking any encoder. -/

open Lean (Json)
open Trovato.Access Trovato.Json

private def field [BEq α] [Repr α] (name : String) (actual expected : α) : Except String Unit :=
  unless actual == expected do throw s!"{name}: expected {repr expected}, decoded {repr actual}"

private def steps : Array AccessStep := #[
  .Bypass, .KindDeny, .StageMissing, .InternalStageAnonymous, .GroupUnreadable, .GroupAllow,
  .GroupDeny, .PublishedFastPath, .PluginDeny, .PluginGrant, .RoleAny, .RoleOwn,
  .RoleOwnUnpublished, .NoGrant, .MediaAdminister, .MediaAny, .MediaOwn, .MediaUsedBy,
  .MediaCreate, .MediaDeny, .CommentPublished, .CommentOwn, .CommentAdminister, .CommentAny,
  .CommentCreate, .CommentPluginGrant, .CommentPluginDeny, .CommentDeny, .TagSiteWide,
  .TagAdminister, .TagTermPermission, .TagOwnerPermission, .TagOwnerGrant, .TagOwnerDeny,
  .TagDeny, .LinkAdminister, .LinkFollow, .LinkDeny, .TileAdminister, .TileDeny,
  .TranslationPublished, .TranslationEdit, .TranslationTranslate, .TranslationDelete,
  .TranslationDeny, .ProfileOwn, .ProfileAdminister, .ProfileView, .ProfileDeny]

private def memberships : Array Trovato.Access.Membership := #[.NotMember, .Pending, .Invited, .Active]
private def visibilities : Array StageVisibilityFact := #[.Public, .Accessible, .Internal]
private def scopes : Array RoleScope := #[.Outsider, .Insider, .Individual]

/-- Each Boolean has a separate row in which it alone is true. -/
private def checkFixture (i : Nat) (j : Json) : Except String Unit := do
  let f ← j.getObjValAs? AccessFacts "facts"
  let d ← j.getObjValAs? AccessDecision "decision"
  field "operation" f.operation "operation"
  field "viewer.id" f.viewer.id "00000000-0000-0000-0000-000000000001"
  field "viewer.authenticated" f.viewer.authenticated (i == 0)
  field "viewer.admin" f.viewer.admin (i == 1)
  field "viewer.background" f.viewer.background (i == 2)
  field "viewer.permissions" f.viewer.permissions ["viewer permission"]
  field "viewer.site_roles" f.viewer.site_roles ["viewer role"]
  field "item.id" f.item.id "00000000-0000-0000-0000-000000000002"
  field "item.author_id" f.item.author_id "00000000-0000-0000-0000-000000000003"
  field "item.item_type" f.item.item_type "item type"
  field "item.published" f.item.published (i == 3)
  field "item.kind" f.item.kind (i : Int)
  field "item.used_by_viewable" f.item.used_by_viewable (i == 9)
  field "item.host_viewable" f.item.host_viewable (i == 10)
  field "item.tag_owned" f.item.tag_owned (i == 13)
  field "item.owner_permission" f.item.owner_permission (i == 14)
  field "item.menu_permission" f.item.menu_permission
    (if i == 15 then some "menu permission" else none)
  field "item.target_viewable" f.item.target_viewable (i == 16)
  field "item.original" f.item.original
    (if 17 ≤ i && i ≤ 20 then some ⟨i == 17, i == 18, i == 19, i == 20⟩ else none)
  field "item.tile_permission" f.item.tile_permission
    (if i == 21 then some "tile permission" else none)
  field "item.account_active" f.item.account_active (i == 22)
  field "plugins" f.plugins [.Neutral, .Deny, .GrantUnpublished, .Grant]
  field "decision.allowed" d.allowed (i == 7)
  field "decision.step" d.step steps[i]!
  match f.stage with
  | .Missing => field "stage.kind" i 12
  | .OfAnotherSite => throw "the fixture has no stage of another site"
  | .Found name vis =>
    if i == 12 then throw "expected missing stage"
    field "stage.machine_name" name "stage name"
    field "stage.visibility" vis visibilities[i % 3]!
  match f.groups with
  | .Unreadable => field "groups.kind" i 12
  | .Read own standing listed groups =>
    if i == 12 then throw "expected unreadable groups"
    field "listed_as_content" listed (i == 6)
    field "own_standing.membership" standing.membership memberships[i % 4]!
    field "own_standing.roles" standing.roles ["own role"]
    match own with
    | none => field "own_type" i 11
    | some t =>
      if i == 11 then throw "expected null own_type"
      field "own_type.machine_name" t.machine_name "own type"
      field "own_type.private" t.«private» (i == 4)
      field "own_type.governs" t.governs ["own operation"]
      let [role] := t.roles | throw "expected one own role"
      field "role.name" role.name "role name"
      field "role.scope" role.scope scopes[i % 3]!
      field "role.site_roles" role.site_roles ["mapped role"]
      field "role.admin" role.admin (i == 5)
      field "role.permissions" role.permissions ["role permission"]
    let [g] := groups | throw "expected one listed group"
    field "group_type.machine_name" g.group_type.machine_name "listed type"
    field "group_type.private" g.group_type.«private» (i == 8)
    field "group_type.governs" g.group_type.governs ["listed operation"]
    field "group_type.roles" g.group_type.roles.length 0
    field "standing.membership" g.standing.membership memberships[(i + 1) % 4]!
    field "standing.roles" g.standing.roles ["listed role"]

def main : IO Unit := do
  let stdin ← IO.getStdin
  for i in [:steps.size] do
    let line ← stdin.getLine
    match Json.parse line >>= checkFixture i with
    | .ok () => pure ()
    | .error msg => throw <| IO.userError s!"fixture {i}: {msg}"
  unless (← stdin.getLine).isEmpty do throw <| IO.userError "unexpected extra fixture"
