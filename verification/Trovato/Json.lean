import Lean.Data.Json
import Trovato.Access
import Trovato.Schema

/-!
# The serde JSON shape of the facts and the decision

Reads `AccessFacts` and writes `AccessDecision` exactly as `serde_json`
does for the Rust types. An enum's strings are its constructor names under
serde's renaming (`Trovato.Schema.snake`, `Trovato.Schema.lower`), read
from the definitions, so the codec and `trovato_spec --schema` agree.
-/

namespace Trovato.Json

open Lean (Json FromJson ToJson fromJson? toJson)
open Trovato.Access Trovato.Schema

/-- Decode an enum from its serde string: the constructor at index `i` of
`names` is `ofNat i`. -/
def enumFromJson {α} (what : String) (names : List String) (ofNat : Nat → α)
    (j : Json) : Except String α := do
  let s ← j.getStr?
  match names.idxOf? s with
  | some i => pure (ofNat i)
  | none => throw s!"unknown {what} `{s}`"

instance : FromJson StageVisibilityFact where
  fromJson? := enumFromJson "visibility" ((ctor_names% StageVisibilityFact).map lower)
    StageVisibilityFact.ofNat
instance : FromJson RoleScope where
  fromJson? := enumFromJson "scope" ((ctor_names% RoleScope).map lower) RoleScope.ofNat
instance : FromJson Trovato.Access.Membership where
  fromJson? := enumFromJson "membership" ((ctor_names% Trovato.Access.Membership).map snake)
    Trovato.Access.Membership.ofNat
instance : FromJson PluginVerdict where
  fromJson? := enumFromJson "verdict" ((ctor_names% PluginVerdict).map snake)
    PluginVerdict.ofNat
instance : FromJson AccessStep where
  fromJson? := enumFromJson "step" ((ctor_names% AccessStep).map snake) AccessStep.ofNat

instance : ToJson AccessStep where
  toJson s := Json.str (((ctor_names% AccessStep).map snake)[s.ctorIdx]!)

private def uuidHyphens := [8, 13, 18, 23]

/-- Recognize the canonical spelling directly, including lowercase hex digits. -/
def isCanonicalUuid (s : String) : Bool :=
  let chars := s.toList
  chars.length == 36 && chars.zipIdx.all fun (c, i) =>
    if uuidHyphens.contains i then c == '-' else c.isHexDigit && !c.isUpper

/-- Extract and format the digits before validating the canonical spelling. -/
def uuidCandidate (s : String) : Except String String := do
  let all := s.toList
  let body :=
    if s.startsWith "urn:uuid:" then all.drop 9
    else if all.length == 38 && all.head? == some '{' && all.getLast? == some '}' then
      (all.drop 1).take 36
    else all
  let digits ←
    if body.length == 32 then pure body
    else if body.length == 36 && uuidHyphens.all (fun i => body[i]! == '-') then
      pure ((List.range 36).zip body |>.filter (fun (i, _) => !uuidHyphens.contains i) |>.map (·.2))
    else throw s!"invalid UUID `{s}`"
  let d := digits.map Char.toLower
  let part (i n : Nat) := String.ofList ((d.drop i).take n)
  return s!"{part 0 8}-{part 8 4}-{part 12 4}-{part 16 4}-{part 20 12}"

/-- A `Uuid` in its canonical spelling, lowercase and hyphenated, as the
`uuid` crate parses it: hyphenated, simple (32 digits), braced or
`urn:uuid:`, in either case. The model compares two ids as strings, so two
spellings of one id must read alike. A string the crate would reject is an
error here too. -/
def canonicalUuid (s : String) : Except String String := do
  if isCanonicalUuid s then return s
  let candidate ← uuidCandidate s
  if isCanonicalUuid candidate then return candidate else throw s!"invalid UUID `{s}`"

/-- Read the `Uuid` field `key`, in its canonical spelling. -/
def getUuid (j : Json) (key : String) : Except String String := do
  canonicalUuid (← j.getObjValAs? String key)

/-- Read the field `key`, or `default` when the object has none: serde's
`#[serde(default)]`. -/
def getOptD [FromJson α] (j : Json) (key : String) (default : α) : Except String α :=
  match j.getObjVal? key with
  | .ok v => fromJson? v
  | .error _ => pure default

instance : FromJson ViewerFacts where
  fromJson? j := return {
    id := ← getUuid j "id"
    authenticated := ← j.getObjValAs? Bool "authenticated"
    admin := ← j.getObjValAs? Bool "admin"
    background := ← j.getObjValAs? Bool "background"
    permissions := ← j.getObjValAs? (List String) "permissions"
    site_roles := ← j.getObjValAs? (List String) "site_roles" }

instance : FromJson OriginalFacts where
  fromJson? j := return {
    content := ← j.getObjValAs? Bool "content"
    viewable := ← j.getObjValAs? Bool "viewable"
    editable := ← j.getObjValAs? Bool "editable"
    deletable := ← j.getObjValAs? Bool "deletable" }

instance : FromJson ItemFacts where
  fromJson? j := return {
    id := ← getUuid j "id"
    item_type := ← j.getObjValAs? String "item_type"
    author_id := ← getUuid j "author_id"
    published := ← j.getObjValAs? Bool "published"
    -- serde's `#[serde(default)]`: a fact file without `kind` is content.
    kind := ← getOptD j "kind" CONTENT_CODE
    -- `#[serde(default)]` too: a fact file without it reads as false.
    used_by_viewable := ← getOptD j "used_by_viewable" false
    host_viewable := ← getOptD j "host_viewable" false
    tag_owned := ← getOptD j "tag_owned" false
    owner_permission := ← getOptD j "owner_permission" false
    menu_permission := ← getOptD j "menu_permission" none
    target_viewable := ← getOptD j "target_viewable" false
    original := ← getOptD j "original" none
    tile_permission := ← getOptD j "tile_permission" none
    account_active := ← getOptD j "account_active" false }

instance : FromJson StageFacts where
  fromJson? j := do
    let kind ← j.getObjValAs? String "kind"
    if kind == "missing" then return StageFacts.Missing
    if kind == "of_another_site" then return StageFacts.OfAnotherSite
    if kind != "found" then throw s!"unknown stage kind `{kind}`"
    let machine_name ← j.getObjValAs? String "machine_name"
    let visibility ← j.getObjValAs? StageVisibilityFact "visibility"
    return StageFacts.Found machine_name visibility

instance : FromJson GroupRoleFacts where
  fromJson? j := return {
    name := ← j.getObjValAs? String "name"
    scope := ← j.getObjValAs? RoleScope "scope"
    site_roles := ← j.getObjValAs? (List String) "site_roles"
    admin := ← j.getObjValAs? Bool "admin"
    permissions := ← j.getObjValAs? (List String) "permissions" }

instance : FromJson GroupTypeFacts where
  fromJson? j := return {
    machine_name := ← j.getObjValAs? String "machine_name"
    «private» := ← j.getObjValAs? Bool "private"
    governs := ← j.getObjValAs? (List String) "governs"
    roles := ← j.getObjValAs? (List GroupRoleFacts) "roles" }

instance : FromJson Standing where
  fromJson? j := return {
    membership := ← j.getObjValAs? Trovato.Access.Membership "membership"
    roles := ← j.getObjValAs? (List String) "roles" }

instance : FromJson GroupStanding where
  fromJson? j := return {
    group_type := ← j.getObjValAs? GroupTypeFacts "group_type"
    standing := ← j.getObjValAs? Standing "standing" }

instance : FromJson GroupAccessFacts where
  fromJson? j := do
    let kind ← j.getObjValAs? String "kind"
    if kind == "unreadable" then return GroupAccessFacts.Unreadable
    if kind != "read" then throw s!"unknown groups kind `{kind}`"
    let own_type : Option GroupTypeFacts ← match ← j.getObjVal? "own_type" with
      | .null => pure none
      | t => some <$> fromJson? t
    let own_standing ← j.getObjValAs? Standing "own_standing"
    let listed_as_content ← j.getObjValAs? Bool "listed_as_content"
    let groups ← j.getObjValAs? (List GroupStanding) "groups"
    return GroupAccessFacts.Read own_type own_standing listed_as_content groups

instance : FromJson AccessFacts where
  fromJson? j := return {
    operation := ← j.getObjValAs? String "operation"
    viewer := ← j.getObjValAs? ViewerFacts "viewer"
    item := ← j.getObjValAs? ItemFacts "item"
    stage := ← j.getObjValAs? StageFacts "stage"
    groups := ← j.getObjValAs? GroupAccessFacts "groups"
    plugins := ← j.getObjValAs? (List PluginVerdict) "plugins" }

/-- serde's `AccessDecision`: `{"allowed":..,"step":..}`. -/
instance : ToJson AccessDecision where
  toJson d := Json.mkObj [("allowed", toJson d.allowed), ("step", toJson d.step)]

instance : ToJson StageVisibilityFact where
  toJson s := Json.str (((ctor_names% StageVisibilityFact).map lower)[s.ctorIdx]!)

instance : ToJson RoleScope where
  toJson s := Json.str (((ctor_names% RoleScope).map lower)[s.ctorIdx]!)

instance : ToJson Trovato.Access.Membership where
  toJson s := Json.str (((ctor_names% Trovato.Access.Membership).map snake)[s.ctorIdx]!)

instance : ToJson PluginVerdict where
  toJson s := Json.str (((ctor_names% PluginVerdict).map snake)[s.ctorIdx]!)

instance : ToJson ViewerFacts where
  toJson f := Json.mkObj [
    ("id", toJson f.id),
    ("authenticated", toJson f.authenticated),
    ("admin", toJson f.admin),
    ("background", toJson f.background),
    ("permissions", toJson f.permissions),
    ("site_roles", toJson f.site_roles)]

instance : ToJson OriginalFacts where
  toJson f := Json.mkObj [
    ("content", toJson f.content),
    ("viewable", toJson f.viewable),
    ("editable", toJson f.editable),
    ("deletable", toJson f.deletable)]

instance : ToJson ItemFacts where
  toJson f := Json.mkObj <| [
    ("id", toJson f.id),
    ("item_type", toJson f.item_type),
    ("author_id", toJson f.author_id),
    ("published", toJson f.published),
    ("kind", toJson f.kind)]
    -- serde's `skip_serializing_if`: false is left out.
    ++ (if f.used_by_viewable then [("used_by_viewable", toJson true)] else [])
    ++ (if f.host_viewable then [("host_viewable", toJson true)] else [])
    ++ (if f.tag_owned then [("tag_owned", toJson true)] else [])
    ++ (if f.owner_permission then [("owner_permission", toJson true)] else [])
    ++ (match f.menu_permission with
      | some p => [("menu_permission", toJson p)]
      | none => [])
    ++ (if f.target_viewable then [("target_viewable", toJson true)] else [])
    ++ (match f.original with
      | some o => [("original", toJson o)]
      | none => [])
    ++ (match f.tile_permission with
      | some p => [("tile_permission", toJson p)]
      | none => [])
    ++ (if f.account_active then [("account_active", toJson true)] else [])

instance : ToJson StageFacts where
  toJson
    | .Missing => Json.mkObj [("kind", "missing")]
    | .OfAnotherSite => Json.mkObj [("kind", "of_another_site")]
    | .Found name visibility => Json.mkObj [
        ("kind", "found"), ("machine_name", toJson name), ("visibility", toJson visibility)]

instance : ToJson GroupRoleFacts where
  toJson f := Json.mkObj [
    ("name", toJson f.name),
    ("scope", toJson f.scope),
    ("site_roles", toJson f.site_roles),
    ("admin", toJson f.admin),
    ("permissions", toJson f.permissions)]

instance : ToJson GroupTypeFacts where
  toJson f := Json.mkObj [
    ("machine_name", toJson f.machine_name),
    ("private", toJson f.«private»),
    ("governs", toJson f.governs),
    ("roles", toJson f.roles)]

instance : ToJson Standing where
  toJson f := Json.mkObj [
    ("membership", toJson f.membership),
    ("roles", toJson f.roles)]

instance : ToJson GroupStanding where
  toJson f := Json.mkObj [
    ("group_type", toJson f.group_type),
    ("standing", toJson f.standing)]

instance : ToJson GroupAccessFacts where
  toJson
    | .Unreadable => Json.mkObj [("kind", "unreadable")]
    | .Read own standing listed groups => Json.mkObj [
        ("kind", "read"), ("own_type", toJson own), ("own_standing", toJson standing),
        ("listed_as_content", toJson listed), ("groups", toJson groups)]

instance : ToJson AccessFacts where
  toJson f := Json.mkObj [
    ("operation", toJson f.operation),
    ("viewer", toJson f.viewer),
    ("item", toJson f.item),
    ("stage", toJson f.stage),
    ("groups", toJson f.groups),
    ("plugins", toJson f.plugins)]

instance : FromJson AccessDecision where
  fromJson? j := return {
    allowed := ← j.getObjValAs? Bool "allowed"
    step := ← j.getObjValAs? AccessStep "step" }

end Trovato.Json
