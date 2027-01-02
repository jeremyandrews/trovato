import Lean.Data.Json
import Trovato.EdgeCache

/-!
# The JSON shape of the edge cache oracle

`trovato_spec --edge-cache` reads one `Input` a line, as the differential
test (`crates/kernel/tests/edge_cache_lean_differential_test.rs`) writes it,
and writes the `Output` of `Trovato.EdgeCache.layer`. Header values travel
as JSON strings and are read as their characters.
-/

namespace Trovato.EdgeCacheJson

open Lean (Json FromJson ToJson fromJson? toJson)
open Trovato.EdgeCache

/-- A JSON array of strings, as their characters. -/
def linesFromJson (j : Json) (field : String) : Except String (List (List Char)) := do
  let xs : Array String ← fromJson? (← j.getObjVal? field)
  return xs.toList.map String.toList

/-- Decode an `Input`. -/
def inputFromJson (j : Json) : Except String Input := do
  let nat (f : String) : Except String Nat := do fromJson? (← j.getObjVal? f)
  let bool (f : String) : Except String Bool := do fromJson? (← j.getObjVal? f)
  let swap : Option String ← fromJson? (j.getObjValD "cache_control_if_sets_cookie")
  return {
    max_age := ← nat "max_age"
    s_maxage := ← nat "s_maxage"
    method_is_get_or_head := ← bool "method_is_get_or_head"
    has_session_cookie := ← bool "has_session_cookie"
    has_authorization := ← bool "has_authorization"
    status_is_200 := ← bool "status_is_200"
    is_html := ← bool "is_html"
    sets_cookie := ← bool "sets_cookie"
    language_publicly_cacheable := ← bool "language_publicly_cacheable"
    plugin_body := ← bool "plugin_body"
    cache_control := ← linesFromJson j "cache_control"
    cache_control_if_sets_cookie := swap.map String.toList
    vary := ← linesFromJson j "vary"
    live := ← bool "live" }

/-- Encode an `Output`. -/
def outputToJson (o : Output) : Json :=
  Json.mkObj [
    ("cache_control", toJson (o.cache_control.map String.ofList)),
    ("vary", toJson (o.vary.map String.ofList))]

/-- Answer one line of the `--edge-cache` mode. -/
def answer (line : String) : String :=
  match Json.parse line >>= inputFromJson with
  | .ok i => (outputToJson (layer i)).compress
  | .error e => (Json.mkObj [("error", Json.str e)]).compress

end Trovato.EdgeCacheJson
