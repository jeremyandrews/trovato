/-!
# The permission model

A model of `crates/kernel/src/permission_model.rs` (B402) and of the scope
table it reads, `required_scope` and `scope_grants` in
`crates/kernel/src/auth_scope.rs` (B419c), written to be read beside them.
Every type mirrors the Rust type of the same name and every definition the
Rust function of the same name, step for step.

A Rust `BTreeSet` is modeled by a `List`: the model only asks membership of
it, so order and repeats change no answer. A `BTreeMap` of role grants is a
list of pairs read with `List.lookup`; the map's keys are distinct, so the
first pair for a key is its only one. A `Uuid` is its canonical string.

The theorems are in `Trovato/PermissionsTheorems.lean`; the access model
(`Trovato/Access.lean`) imports this file and asks `may` for the viewer's
permissions, so the permission model is defined here once.
-/

namespace Trovato.Permissions

/-! ## Scopes (`auth_scope.rs`) -/

/-- `Scope`, in the order Rust derives `Ord` for it: `ContentRead` is the
narrowest, `Full` the widest. -/
inductive Scope where
  | ContentRead | ContentWrite | Full
  deriving Repr, DecidableEq, Inhabited

/-- The derived `Ord` of `Scope`, as a number. -/
def Scope.rank : Scope → Nat
  | .ContentRead => 0
  | .ContentWrite => 1
  | .Full => 2

/-- `READ_PERMISSIONS`: what `content:read` grants, by exact name. -/
def READ_PERMISSIONS : List String :=
  ["access content", "access files", "access user profiles", "search content",
   "view own unpublished content", "view latest version", "view revisions",
   "view post access counter"]

/-- `WRITE_PERMISSIONS`: what `content:write` adds, by exact name. -/
def WRITE_PERMISSIONS : List String :=
  ["create content", "edit own content", "edit any content", "delete own content",
   "delete any content", "publish content", "post comments", "edit own comments",
   "edit any comment", "delete own comments", "delete any comment", "use filtered_html",
   "use full_html"]

/-- `str::split_once(' ')`, on characters: the text before the first space
and the text after it, `none` when there is no space. -/
def splitOnce : List Char → Option (List Char × List Char)
  | [] => none
  | c :: rest =>
    if c == ' ' then some ([], rest)
    else (splitOnce rest).map fun (a, b) => (c :: a, b)

/-- The `word` closure of `required_scope`: one machine name word, non empty,
of ASCII lowercase letters, digits and `_`. -/
def word (s : List Char) : Bool :=
  !s.isEmpty && s.all fun c => c.isLower || c.isDigit || c == '_'

/-- `required_scope`: the narrowest scope that grants `permission`. -/
def requiredScope (permission : String) : Scope :=
  if READ_PERMISSIONS.contains permission then .ContentRead
  else if WRITE_PERMISSIONS.contains permission then .ContentWrite
  else
    let (op, rest) := (splitOnce permission.toList).getD ([], [])
    let scope? : Option Scope :=
      if op == "view".toList then some .ContentRead
      else if op == "create".toList || op == "edit".toList || op == "update".toList
          || op == "delete".toList then some .ContentWrite
      else none
    match scope? with
    | none => .Full
    | some scope =>
      let shaped := match splitOnce rest with
        -- `{op} any {type}` and `{op} own {type}`; `create` has neither.
        | some (a, name) =>
          if a == "any".toList || a == "own".toList then op != "create".toList && word name
          -- `{op} {type} content`.
          else name == "content".toList && word a
        | none => false
      if shaped then scope else .Full

/-- `scope_grants`: whether holding `ceiling` as the widest scope grants
`permission`. -/
def scopeGrants (ceiling : Scope) (permission : String) : Bool :=
  decide ((requiredScope permission).rank ≤ ceiling.rank)

/-! ## Roles (`models/role.rs`, `well_known`) -/

/-- `RoleId`: a role's `Uuid`, as its canonical string. -/
abbrev RoleId := String

/-- `well_known::ANONYMOUS_ROLE_ID`, `Uuid::from_u128(1)`. -/
def ANONYMOUS_ROLE_ID : RoleId := "00000000-0000-0000-0000-000000000001"
/-- `well_known::AUTHENTICATED_ROLE_ID`, `Uuid::from_u128(2)`. -/
def AUTHENTICATED_ROLE_ID : RoleId := "00000000-0000-0000-0000-000000000002"

/-- `RoleGrants`: every role's grants, role id to the permissions it grants.
This is what the site configured, and the only source of a permission. -/
abbrev RoleGrants := List (RoleId × List String)

/-- `role_grants.get(&role)`, an absent role granting nothing. -/
def grantsOf (g : RoleGrants) (role : RoleId) : List String :=
  (g.lookup role).getD []

/-! ## Write permissions (`WRITE_PERMISSION_MARKERS`, `is_write_permission`) -/

/-- `WRITE_PERMISSION_MARKERS`: words that make a permission name a write. -/
def WRITE_PERMISSION_MARKERS : List String :=
  ["create", "edit", "delete", "post", "administer", "use editorial transition"]

/-- `str::contains` on characters: `needle` occurs in `hay`. -/
def isInfix (needle : List Char) : List Char → Bool
  | [] => needle.isEmpty
  | c :: rest => needle.isPrefixOf (c :: rest) || isInfix needle rest

/-- `is_write_permission`: the name carries a marker as a whole word (or
phrase), or a plugin declared it a write. -/
def isWritePermission (permission : String) (pluginDeclared : List String) : Bool :=
  pluginDeclared.contains permission ||
    WRITE_PERMISSION_MARKERS.any fun m =>
      isInfix (" " ++ m ++ " ").toList (" " ++ permission ++ " ").toList

/-! ## Principals (`Kind`, `Principal`) -/

/-- `Kind`: who is asking. -/
inductive Kind where
  /-- A visitor with no session: the anonymous role and nothing else. -/
  | Anonymous
  /-- A signed in user and their assigned roles. -/
  | User (roles : List RoleId)
  /-- A signed in user holding a role with `is_admin`, and their roles. -/
  | Admin (roles : List RoleId)
  /-- The kernel's background principal, the `system` service account. -/
  | System (roles : List RoleId)
  deriving Repr, Inhabited

/-- `Principal`: a kind and, when it acts through a token, the token's scopes.
`some []` is a token with no scope: it grants nothing. -/
structure Principal where
  kind : Kind
  token : Option (List Scope)
  deriving Repr, Inhabited

/-- The widest of `scopes` (`iter().max()`), `none` for no scope. With three
totally ordered scopes, the widest is the first of `Full`, `ContentWrite`,
`ContentRead` the list holds. -/
def ceilingOf (scopes : List Scope) : Option Scope :=
  if scopes.contains .Full then some .Full
  else if scopes.contains .ContentWrite then some .ContentWrite
  else if scopes.contains .ContentRead then some .ContentRead
  else none

namespace Principal

/-- `Principal::ceiling`. -/
def ceiling (p : Principal) : Option Scope := p.token.bind ceilingOf

/-- `Principal::unrestricted`: no token, or one with `full`. -/
def unrestricted (p : Principal) : Bool :=
  p.token.isNone || p.ceiling == some .Full

/-- `Principal::in_scope`: always true without a token. -/
def inScope (p : Principal) (permission : String) : Bool :=
  match p.token with
  | none => true
  | some _ =>
    match p.ceiling with
    | none => false
    | some c => scopeGrants c permission

/-- `Principal::roles`: the roles whose grants this principal holds. A signed
in user (administrator or not) gets the implicit authenticated role and never
the anonymous one. -/
def roles (p : Principal) : List RoleId :=
  match p.kind with
  | .Anonymous => [ANONYMOUS_ROLE_ID]
  | .User roles | .Admin roles => (roles ++ [AUTHENTICATED_ROLE_ID]).filter (· != ANONYMOUS_ROLE_ID)
  | .System roles => roles

/-- `matches!(self.kind, Kind::Admin { .. })`. -/
def isAdminKind (p : Principal) : Bool :=
  match p.kind with
  | .Admin _ => true
  | _ => false

/-- `Principal::is_admin`: an administrator whose bypass is in force. -/
def isAdmin (p : Principal) : Bool := p.isAdminKind && p.unrestricted

/-- `Principal::is_background`. -/
def isBackground (p : Principal) : Bool :=
  match p.kind with
  | .System _ => true
  | _ => false

/-- `Principal::bypasses_access`: the one bypass of the model. -/
def bypassesAccess (p : Principal) : Bool := p.isAdmin

/-- `Principal::effective_permissions`: what the roles grant, narrowed by the
token. The administrator's bypass is not part of the set. -/
def effectivePermissions (p : Principal) (g : RoleGrants) : List String :=
  (p.roles.flatMap (grantsOf g)).filter p.inScope

/-- `Principal::allows`: the one decision, given a test of what the roles
grant. -/
def allows (p : Principal) (granted : String → Bool) (permission : String) : Bool :=
  if p.isAdmin then true
  else if !p.inScope permission then false
  else match p.kind with
    -- An administrator through a narrower token holds what the scope grants.
    | .Admin _ => true
    | .Anonymous | .User _ | .System _ => granted permission

end Principal

/-- `effective_permissions`: what `p` holds of `g`. -/
def effectivePermissions (p : Principal) (g : RoleGrants) : List String :=
  p.effectivePermissions g

/-- `may`: whether `p` may do what `permission` names under `g`. -/
def may (p : Principal) (g : RoleGrants) (permission : String) : Bool :=
  p.allows (fun q => (p.effectivePermissions g).contains q) permission

/-! ## What the theorems speak of -/

/-- Every permission the principal's roles grant, before the token narrows
them: the union of its roles' grants. -/
def roleUnion (p : Principal) (g : RoleGrants) : List String :=
  p.roles.flatMap (grantsOf g)

/-- The role grants this principal may use: each permission one of its roles
grants that `may` allows. The access model reads the viewer's permissions
from this (`Trovato.Access.viewer_of`); it equals `effectivePermissions`
(`mem_heldPermissions`), which is the set the Rust hands the access rule. -/
def heldPermissions (p : Principal) (g : RoleGrants) : List String :=
  (roleUnion p g).filter (may p g)

/-- The named bypasses, the only way to hold a permission no role grants:
an administrator with no token or a `full` one (`isAdmin`), or an
administrator through a narrower token, for what that scope grants. -/
def namedBypass (p : Principal) (permission : String) : Prop :=
  p.isAdmin = true ∨ (p.isAdminKind = true ∧ p.inScope permission = true)

end Trovato.Permissions
