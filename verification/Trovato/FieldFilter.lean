import Lean.Data.Json

/-!
# The Gather field filter (B400b)

A model of the field projections and the field filter of an Item gather:
`field_projection_map`, `whole_fields_projection_keys` and `filter_row_fields`
in `crates/kernel/src/gather/access.rs`, and the names
`GatherService::apply_field_filtering` asks the field access decision about.
The decision itself (`tap_field_access`) is a stand in `may`: whether the
viewer may read the item field of that name. The theorems are in
`Trovato/FieldFilterTheorems.lean`.

A projected row is a JSON object; only a column holding an object (the
`fields` column, or a projection of it) has keys to filter, so a cell is
either an object's entries or something else.
-/

namespace Trovato.FieldFilter

open Lean (Json)

/-- A cell of a projected row. -/
inductive Cell where
  | obj (entries : List (String × Json))
  | other (value : Json)

/-- A projected row, `row_to_json`: its columns in order. -/
abbrev Row := List (String × Cell)

/-- `QueryField`: the name projected (`fields.x`, a plain column, or `fields`
itself) and its label. -/
structure QueryField where
  field_name : String
  label : Option String

/-- `QueryField::result_key`: the key the field takes in a result row. A
`fields.` path takes its label or the path; a plain column its own name. -/
def QueryField.result_key (f : QueryField) : String :=
  if f.field_name.startsWith "fields." then
    f.label.getD (f.field_name.drop "fields.".length).toString
  else f.field_name

/-- The top level field a `fields.` path names: its first segment. -/
def topField (path : String) : String :=
  (path.splitOn ".").headD path

/-- `field_projection_map`: each output key that comes from a dynamic item
field, with the item field the decision is keyed on. -/
def field_projection_map (fields : List QueryField) : List (String × String) :=
  fields.filterMap fun f =>
    if f.field_name.startsWith "fields." then
      some (f.result_key, topField (f.field_name.drop "fields.".length).toString)
    else none

/-- `whole_fields_projection_keys`: the output keys of projections of the
whole `fields` column. -/
def whole_fields_projection_keys (fields : List QueryField) : List String :=
  (fields.filter fun f => f.field_name == "fields").map QueryField.result_key

/-- Per name decisions: `false` drops the field. -/
abbrev Decisions := List (String × Bool)

/-- A name's decision; a name with none is kept (fail open). -/
def decision (d : Decisions) (name : String) : Option Bool :=
  (d.find? fun p => p.1 == name).map (·.2)

/-- `retain_allowed_fields`: remove every entry `decisions` denies. -/
def retainAllowed (entries : List (String × Json)) (d : Decisions) : List (String × Json) :=
  entries.filter fun e => (decision d e.1).getD true

/-- Filter the nested object of every column whose key satisfies `p`. -/
def filterObjects (row : Row) (p : String → Bool) (d : Decisions) : Row :=
  row.map fun (e : String × Cell) =>
    match e with
    | (k, Cell.obj es) => if p k then (k, Cell.obj (retainAllowed es d)) else e
    | _ => e

/-- `filter_row_fields`. -/
def filter_row_fields (row : Row) (is_star : Bool) (field_map : List (String × String))
    (whole_fields_keys output_keys : List String) (decisions : Option Decisions) : Row :=
  if is_star then
    match decisions with
    | some d => filterObjects row (· == "fields") d
    | none => row
  else
    let whole := match decisions with
      | some d => filterObjects row whole_fields_keys.contains d
      | none => row
    let denied := (field_map.filter fun (_, item) =>
      match decisions with
      | some d => (decision d item).map (!·) |>.getD false
      | none => false).map (·.1)
    whole.filter fun (k, _) => output_keys.contains k && !denied.contains k

/-- The nested keys of the object columns of `row` named `key`. -/
def namesOf (row : Row) (key : String) : List String :=
  row.flatMap fun (k, c) =>
    match c with
    | .obj es => if k == key then es.map (·.1) else []
    | .other _ => []

/-- The field names `apply_field_filtering` asks the decision about. -/
def askedNames (row : Row) (is_star : Bool) (field_map : List (String × String))
    (whole_fields_keys : List String) : List String :=
  if is_star then namesOf row "fields"
  else field_map.map (·.2) ++ whole_fields_keys.flatMap (namesOf row)

/-- `apply_field_filtering` for one row, with `may name` standing for the
viewer's field access decision on the field `name`: ask for each name, then
`filter_row_fields`. A row with no `type` is left alone (`hasType` false). -/
def apply_field_filtering (may : String → Bool) (hasType : Bool) (row : Row) (is_star : Bool)
    (field_map : List (String × String)) (whole_fields_keys output_keys : List String) : Row :=
  let asked := askedNames row is_star field_map whole_fields_keys
  filter_row_fields row is_star field_map whole_fields_keys output_keys
    (if hasType then some (asked.map fun n => (n, may n)) else none)

/-- The whole call site in `fetch_access_filtered`: a gather with `fields`
(none listed means `SELECT item.*`) filters one row. -/
def filter_gather_row (may : String → Bool) (hasType : Bool) (fields : List QueryField) (row : Row) :
    Row :=
  apply_field_filtering may hasType row fields.isEmpty (field_projection_map fields)
    (whole_fields_projection_keys fields) (fields.map QueryField.result_key)

end Trovato.FieldFilter
