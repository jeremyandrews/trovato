import Lean.Data.Json
import Trovato.PageCache

/-!
# The JSON shape of the page cache oracle

`trovato_spec --page-cache` reads one run a line, as the differential test
(`crates/kernel/tests/page_cache_lean_differential_test.rs`) writes it: the
settings and a list of steps. It writes the answer of every step of
`Trovato.PageCache.step`, run from the empty Redis `init`, and for each
lookup the key's preimage in hex, which the test hashes and compares with
the Rust key.

Strings the key measures in bytes travel as JSON strings and are read as
their UTF 8 bytes. A body is `body` followed by `pad` copies of `pad_char`,
so a body around the size cap does not cross the pipe a megabyte at a time;
an answer carries a stored body's length in bytes and its first 64
characters (the test compares the whole body a hit serves with the one it
stored itself).
-/

namespace Trovato.PageCacheJson

open Lean (Json fromJson? toJson)
open Trovato.PageCache

/-- A string's UTF 8 bytes. -/
def bytesOf (s : String) : Bytes := s.toUTF8.toList.map UInt8.toNat

/-- One byte as two lowercase hex digits. -/
def hexByte (b : Nat) : String :=
  let d (n : Nat) : Char := if n < 10 then Char.ofNat (48 + n) else Char.ofNat (87 + n)
  String.ofList [d (b / 16 % 16), d (b % 16)]

/-- Bytes in lowercase hex. -/
def hex (bs : Bytes) : String := String.join (bs.map hexByte)

/-- A JSON array of strings, as their characters. -/
def linesFromJson (j : Json) (field : String) : Except String (List (List Char)) := do
  let xs : Array String ← fromJson? (← j.getObjVal? field)
  return xs.toList.map String.toList

/-- Decode a `Request`. -/
def requestFromJson (j : Json) : Except String Request := do
  let bool (f : String) : Except String Bool := do fromJson? (← j.getObjVal? f)
  let str (f : String) : Except String String := do fromJson? (← j.getObjVal? f)
  let host : Option String ← fromJson? (j.getObjValD "host")
  let requested : Option String ← fromJson? (j.getObjValD "requested")
  let tenant ← str "tenant"
  return {
    get_or_head := ← bool "get_or_head"
    head := ← bool "head"
    has_session_cookie := ← bool "has_session_cookie"
    has_authorization := ← bool "has_authorization"
    host := host.map bytesOf
    tenant := bytesOf tenant
    site := tenant
    tenant_from_header := ← bool "tenant_from_header"
    https := ← bool "https"
    requested := requested.map bytesOf
    path := bytesOf (← str "path")
    query := bytesOf (← str "query") }

/-- Decode a `Response`. -/
def responseFromJson (j : Json) : Except String Response := do
  let bool (f : String) : Except String Bool := do fromJson? (← j.getObjVal? f)
  let nat (f : String) : Except String Nat := do fromJson? (← j.getObjVal? f)
  let ct : Option String ← fromJson? (j.getObjValD "content_type")
  let cl : Option String ← fromJson? (j.getObjValD "content_language")
  let swap : Option String ← fromJson? (j.getObjValD "cache_control_if_sets_cookie")
  let body : String ← fromJson? (← j.getObjVal? "body")
  let padChar : String ← fromJson? (← j.getObjVal? "pad_char")
  let tags : Array String ← fromJson? (← j.getObjVal? "tags")
  let c := padChar.toList.headD 'x'
  return {
    status := ← nat "status"
    content_type := ct
    content_language := cl
    sets_cookie := ← bool "sets_cookie"
    language_publicly_cacheable := ← bool "language_publicly_cacheable"
    plugin_body := ← bool "plugin_body"
    cache_control := ← linesFromJson j "cache_control"
    cache_control_if_sets_cookie := swap.map String.toList
    vary := ← linesFromJson j "vary"
    sandboxed := ← bool "sandboxed"
    size_known := ← bool "size_known"
    body := body.pushn c (← nat "pad")
    body_utf8 := ← bool "body_utf8"
    tags := tags.toList
    map := ← bool "map" }

/-- Decode one step. -/
def eventFromJson (j : Json) : Except String Event := do
  let op : String ← fromJson? (← j.getObjVal? "op")
  let rid : Except String Nat := do fromJson? (← j.getObjVal? "rid")
  match op with
  | "lookup" => return .lookup (← rid) (← requestFromJson (← j.getObjVal? "request"))
  | "store" =>
    let ep : String ← fromJson? (← j.getObjVal? "epoch")
    return .store (← rid) (← responseFromJson (← j.getObjVal? "response")) ep
  | "check" => return .check (← rid)
  | "evict" => return .evict (← rid)
  | "commit" => return .commit (← rid)
  | "invalidate" =>
    let batch : Array Json ← fromJson? (← j.getObjVal? "batch")
    let batch ← batch.toList.mapM fun b => do
      let site : Option String ← fromJson? (b.getObjValD "site")
      let tags : Array String ← fromJson? (← b.getObjVal? "tags")
      return (site, tags.toList)
    let all : Bool ← fromJson? (← j.getObjVal? "all")
    return .invalidate batch all
  | "expire" =>
    let r ← requestFromJson (← j.getObjVal? "request")
    return .expire ((lookupKey r).getD [])
  | other => throw s!"unknown op {other}"

/-- Encode an entry a hit served. -/
def entryToJson (e : Entry) : Json :=
  Json.mkObj [
    ("status", toJson e.status),
    ("content_type", toJson e.content_type),
    ("content_language", toJson e.content_language),
    ("body_len", toJson e.body.utf8ByteSize),
    ("body_head", toJson (e.body.take 64).copy),
    ("tags", toJson (e.tags.map fieldString)),
    ("versions", toJson e.versions),
    ("recorded", toJson e.recorded),
    ("site", toJson e.site),
    ("map", toJson e.map)]

/-- Encode one answer; a lookup's carries its key. -/
def outputToJson (ev : Event) (o : Output) : Json :=
  let key : Json := match ev with
    | .lookup _ r => match lookupKey r with
      | some k => Json.str (hex k)
      | none => Json.null
    | _ => Json.null
  match o with
  | .bypass => Json.mkObj [("kind", "bypass"), ("key", key)]
  | .found => Json.mkObj [("kind", "found"), ("key", key)]
  | .miss => Json.mkObj [("kind", "miss"), ("key", key)]
  | .hit e => Json.mkObj [("kind", "hit"), ("entry", entryToJson e)]
  | .stored b => Json.mkObj [("kind", "stored"), ("stored", toJson b)]
  | .done => Json.mkObj [("kind", "done")]

/-- Answer one line of the `--page-cache` mode. -/
def answer (line : String) : String :=
  let parsed : Except String (Config × List Event) := do
    let j ← Json.parse line
    let c ← j.getObjVal? "config"
    let max_age : Nat ← fromJson? (← c.getObjVal? "max_age")
    let s_maxage : Nat ← fromJson? (← c.getObjVal? "s_maxage")
    let evs : Array Json ← fromJson? (← j.getObjVal? "events")
    let evs ← evs.toList.mapM eventFromJson
    return ({ max_age, s_maxage, isHtml := isHtmlContentType }, evs)
  match parsed with
  | .ok (cfg, evs) =>
    let outs := outputs cfg init evs
    (Json.mkObj [("outputs", Json.arr ((evs.zip outs).map fun (ev, o) =>
      outputToJson ev o).toArray)]).compress
  | .error e => (Json.mkObj [("error", Json.str e)]).compress

end Trovato.PageCacheJson
