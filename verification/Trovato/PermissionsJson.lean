import Lean.Data.Json
import Trovato.Permissions
import Trovato.Json

/-!
# The JSON shape of the permission oracle

`trovato_spec --permissions` reads one case a line, as the differential test
(`crates/kernel/tests/permission_lean_differential_test.rs`) writes it:

    {"principal": {"kind": "user", "roles": ["<uuid>", ...], "token": null},
     "role_grants": [["<uuid>", ["access content", ...]], ...],
     "permissions": ["edit any page", ...],
     "plugin_declared": ["plugin_x write thing", ...]}

`kind` is `anonymous`, `user`, `admin` or `system` (`roles` is ignored for
`anonymous`); `token` is `null` for a session or the list of the token's
scopes in their stored names. It writes what the model says of the principal
and of each permission, in order:

    {"roles": [...], "effective": [...], "ceiling": null, "is_admin": false,
     "is_background": false, "bypasses_access": false,
     "may": [...], "in_scope": [...], "required_scope": [...], "is_write": [...]}

`trovato_spec --access-principal` reads `{"principal", "role_grants",
"facts"}`, with `facts` an `AccessFacts` as serde writes it, and writes the
`AccessDecision` of `Trovato.Access.decide`: the access rule for that
principal, whose viewer permissions, administrator and background flags
come from the permission model and not from `facts`.
-/

namespace Trovato.PermissionsJson

open Lean (Json FromJson ToJson fromJson? toJson)
open Trovato.Permissions

/-- A scope by its stored name (`Scope::parse`). -/
def scopeFromJson (j : Json) : Except String Scope := do
  match ← j.getStr? with
  | "content:read" => pure .ContentRead
  | "content:write" => pure .ContentWrite
  | "full" => pure .Full
  | s => throw s!"unknown scope `{s}`"

/-- `Scope::as_str`. -/
def scopeName : Scope → String
  | .ContentRead => "content:read"
  | .ContentWrite => "content:write"
  | .Full => "full"

/-- Decode a `Principal`. -/
def principalFromJson (j : Json) : Except String Principal := do
  let kind ← (← j.getObjVal? "kind").getStr?
  let roles : Array String ←
    (fromJson? (j.getObjValD "roles") : Except String (Array String)) <|> pure #[]
  let roles := roles.toList
  let kind ← match kind with
    | "anonymous" => pure Kind.Anonymous
    | "user" => pure (Kind.User roles)
    | "admin" => pure (Kind.Admin roles)
    | "system" => pure (Kind.System roles)
    | k => throw s!"unknown principal kind `{k}`"
  let token ← match j.getObjValD "token" with
    | .null => pure none
    | t => do
      let arr ← t.getArr?
      pure (some (← arr.toList.mapM scopeFromJson))
  return { kind, token }

/-- Decode the role grants: a list of `[role id, [permission, ...]]`. -/
def grantsFromJson (j : Json) : Except String RoleGrants := do
  let arr ← j.getArr?
  arr.toList.mapM fun pair => do
    let role : String ← fromJson? (← pair.getArrVal? 0)
    let perms : Array String ← fromJson? (← pair.getArrVal? 1)
    pure (role, perms.toList)

/-- Answer one `--permissions` case. -/
def permissionsAnswer (j : Json) : Except String Json := do
  let p ← principalFromJson (← j.getObjVal? "principal")
  let g ← grantsFromJson (← j.getObjVal? "role_grants")
  let perms : Array String ← fromJson? (← j.getObjVal? "permissions")
  let declared : Array String ←
    (fromJson? (j.getObjValD "plugin_declared") : Except String (Array String)) <|> pure #[]
  let perms := perms.toList
  return Json.mkObj [
    ("roles", toJson p.roles),
    ("effective", toJson (effectivePermissions p g)),
    ("ceiling", match p.ceiling with
      | none => Json.null
      | some c => Json.str (scopeName c)),
    ("is_admin", toJson p.isAdmin),
    ("is_background", toJson p.isBackground),
    ("bypasses_access", toJson p.bypassesAccess),
    ("may", toJson (perms.map (may p g))),
    ("in_scope", toJson (perms.map p.inScope)),
    ("required_scope", toJson (perms.map (scopeName ∘ requiredScope))),
    ("is_write", toJson (perms.map (isWritePermission · declared.toList)))]

/-- Answer one `--access-principal` case. -/
def accessAnswer (j : Json) : Except String Json := do
  let p ← principalFromJson (← j.getObjVal? "principal")
  let g ← grantsFromJson (← j.getObjVal? "role_grants")
  let facts : Trovato.Access.AccessFacts ← fromJson? (← j.getObjVal? "facts")
  return toJson (Trovato.Access.decide p g facts)

/-- Answer one line with `f`, an error as `{"error": ...}`. -/
def answer (f : Json → Except String Json) (line : String) : String :=
  match Json.parse line >>= f with
  | .ok out => out.compress
  | .error e => (Json.mkObj [("error", Json.str e)]).compress

end Trovato.PermissionsJson
