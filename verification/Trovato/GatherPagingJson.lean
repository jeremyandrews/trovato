import Lean.Data.Json
import Trovato.Json
import Trovato.GatherPagingTheorems
import Trovato.FieldFilterTheorems

/-!
# The JSON shape of the Gather oracles (B400b)

`trovato_spec --paging` reads one paging case a line and writes the page the
plan returns; `trovato_spec --fields` reads one field filter case a line and
writes the filtered row. The differential test
(`crates/kernel/tests/gather_lean_differential_test.rs`) writes the cases and
compares the answers with the Rust.
-/

namespace Trovato.GatherPagingJson

open Lean (Json FromJson ToJson fromJson? toJson)
open Trovato.GatherPaging Trovato.FieldFilter

/-- Decode a row: its id, sort key and access facts. The facts are an object,
or the index of an entry of the case's `facts_table`, which holds each
distinct facts value once. -/
def rowFromJson (table : Array Trovato.Access.AccessFacts) (j : Json) :
    Except String GatherPaging.Row := do
  let id : Nat ← fromJson? (← j.getObjVal? "id")
  let key : Int ← fromJson? (← j.getObjVal? "key")
  let factsJ ← j.getObjVal? "facts"
  let facts : Trovato.Access.AccessFacts ← match factsJ.getNat? with
    | .ok i => match table[i]? with
      | some f => pure f
      | none => throw s!"facts index {i} is past the facts table"
    | .error _ => fromJson? factsJ
  return { id, key, facts }

/-- Answer one paging case. -/
def pagingAnswer (j : Json) : Except String Json := do
  let tableJ := (j.getObjValD "facts_table").getArr?.toOption.getD #[]
  let table ← tableJ.mapM fun f => (fromJson? f : Except String Trovato.Access.AccessFacts)
  let rowsJ ← (← j.getObjVal? "rows").getArr?
  let rows ← rowsJ.toList.mapM (rowFromJson table)
  let nat (f : String) : Except String Nat := do fromJson? (← j.getObjVal? f)
  let page ← nat "page"
  let size ← nat "size"
  let cfg : Config :=
    { fetch_factor := ← nat "fetch_factor", max_scan := ← nat "max_scan"
      max_backfill_rounds := ← nat "max_rounds" }
  if size = 0 then throw "size must be positive" else
  if page = 0 then throw "page must be positive" else
  if hn : (rows.map (·.id)).Nodup then
    let db := Db.ofRows rows hn
    let p := plan db cfg page size
    let ids (l : List GatherPaging.Row) : Json := toJson (l.map (·.id))
    let c := orderRows rows
    let region := decide (rows.length < cfg.max_scan) ||
      decide (page * size ≤ ((c.take cfg.max_scan).filter Row.visible).length)
    return Json.mkObj [
      ("ids", ids p.rows),
      ("capped", toJson p.capped),
      ("total", toJson p.total),
      ("total_is_lower_bound", toJson p.total_is_lower_bound),
      ("expected", ids (filterThenPaginate c page size)),
      ("in_region", toJson region)]
  else throw "row ids must be unique"

/-- Decode a projected row: the entries of an object column become `Cell.obj`. -/
def rowOfJson (j : Json) : Except String FieldFilter.Row := do
  let o ← j.getObj?
  return o.toList.map fun (k, v) =>
    (k, match v.getObj? with
      | .ok inner => Cell.obj inner.toList
      | .error _ => Cell.other v)

/-- Encode a projected row. -/
def rowToJson (r : FieldFilter.Row) : Json :=
  Json.mkObj (r.map fun (k, c) =>
    (k, match c with
      | .obj es => Json.mkObj es
      | .other v => v))

def fieldFromJson (j : Json) : Except String QueryField := do
  let name : String ← fromJson? (← j.getObjVal? "field_name")
  let label : Option String ← fromJson? (j.getObjValD "label")
  return { field_name := name, label }

/-- Answer one field filter case: `fields` (the gather's projections, none
meaning `item.*`), the `denied` item field names, the `row`, and whether it
has a `type`. -/
def fieldsAnswer (j : Json) : Except String Json := do
  let fieldsJ ← (← j.getObjVal? "fields").getArr?
  let fields ← fieldsJ.toList.mapM fieldFromJson
  let denied : List String ← fromJson? (← j.getObjVal? "denied")
  let hasType : Bool ← fromJson? (← j.getObjVal? "has_type")
  let row ← rowOfJson (← j.getObjVal? "row")
  let may (n : String) : Bool := !denied.contains n
  return rowToJson (filter_gather_row may hasType fields row)

/-- Answer one line of either mode. -/
def answer (f : Json → Except String Json) (line : String) : String :=
  match Json.parse line >>= f with
  | .ok j => j.compress
  | .error e => (Json.mkObj [("error", Json.str e)]).compress

end Trovato.GatherPagingJson
