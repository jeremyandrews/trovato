import Lean
import Trovato.Access

/-!
# The model's shape, read from its own definitions

`field_names% T` is the list of a structure's field names and
`ctor_names% T` the list of an inductive type's constructor names, both
read from the definitions at compile time, so neither can drift from the
model. `ctor_params% T.C` is a constructor's parameter names.

`schema` is what `trovato_spec --schema` prints: every structure's fields
and every enum's variants, under the names serde gives them. The Rust
unit test `lean_schema` in `crates/kernel/src/access/lean_schema_test.rs`
builds the same text from serde and compares it with
`verification/schema.txt`; CI compares that file with this output.
-/

namespace Trovato.Schema

open Lean Elab Term Meta

/-- The field names of a structure, as strings. -/
elab "field_names% " id:ident : term => do
  let n ← realizeGlobalConstNoOverloadWithInfo id
  let env ← getEnv
  unless isStructure env n do throwError "{n} is not a structure"
  let names := (getStructureFields env n).toList.map (·.toString (escape := false))
  return toExpr names

/-- The constructor names of an inductive type, as strings. -/
elab "ctor_names% " id:ident : term => do
  let n ← realizeGlobalConstNoOverloadWithInfo id
  let .inductInfo info ← getConstInfo n | throwError "{n} is not an inductive type"
  return toExpr (info.ctors.map (·.getString!))

/-- The parameter names of a constructor, as strings. -/
elab "ctor_params% " id:ident : term => do
  let n ← realizeGlobalConstNoOverloadWithInfo id
  let .ctorInfo info ← getConstInfo n | throwError "{n} is not a constructor"
  let names ← forallTelescope info.type fun xs _ =>
    xs.toList.mapM fun x => return (← x.fvarId!.getUserName).toString (escape := false)
  return toExpr (names.drop info.numParams)

/-- serde's `rename_all = "snake_case"`: `NotMember` → `not_member`. -/
def snake (s : String) : String :=
  String.ofList <| (s.toList.foldl (fun (acc : List Char) c =>
    if c.isUpper then
      (if acc.isEmpty then acc else acc ++ ['_']) ++ [c.toLower]
    else acc ++ [c]) [])

/-- serde's `rename_all = "lowercase"`: `Public` → `public`. -/
def lower (s : String) : String := String.ofList (s.toList.map Char.toLower)

open Trovato.Access

/-- One line per type, in the order `decide.rs` declares them. -/
def schema : List String :=
  let line (head : String) (names : List String) :=
    " ".intercalate ((head ++ ":") :: names)
  let struct (name : String) := line s!"struct {name}"
  let enum (name : String) := line s!"enum {name}"
  let tagged (name variant : String) := line s!"tagged {name}.{variant}"
  [ struct "AccessFacts" (field_names% AccessFacts),
    struct "ViewerFacts" (field_names% ViewerFacts),
    struct "ItemFacts" (field_names% ItemFacts),
    struct "OriginalFacts" (field_names% OriginalFacts),
    enum "StageVisibilityFact" ((ctor_names% StageVisibilityFact).map lower),
    tagged "StageFacts" (snake "Missing") (ctor_params% StageFacts.Missing),
    tagged "StageFacts" (snake "OfAnotherSite") (ctor_params% StageFacts.OfAnotherSite),
    tagged "StageFacts" (snake "Found") (ctor_params% StageFacts.Found),
    struct "GroupRoleFacts" (field_names% GroupRoleFacts),
    enum "RoleScope" ((ctor_names% RoleScope).map lower),
    struct "GroupTypeFacts" (field_names% GroupTypeFacts),
    enum "Membership" ((ctor_names% Trovato.Access.Membership).map snake),
    struct "Standing" (field_names% Standing),
    struct "GroupStanding" (field_names% GroupStanding),
    tagged "GroupAccessFacts" (snake "Unreadable") (ctor_params% GroupAccessFacts.Unreadable),
    tagged "GroupAccessFacts" (snake "Read") (ctor_params% GroupAccessFacts.Read),
    enum "PluginVerdict" ((ctor_names% PluginVerdict).map snake),
    enum "AccessStep" ((ctor_names% AccessStep).map snake),
    struct "AccessDecision" (field_names% AccessDecision) ]

/-- Every constructor of `GroupAccessFacts` and `StageFacts` is in `schema`. -/
example : (ctor_names% StageFacts) = ["Missing", "OfAnotherSite", "Found"] := rfl
example : (ctor_names% GroupAccessFacts) = ["Unreadable", "Read"] := rfl

end Trovato.Schema
