import Trovato.Access
import Trovato.Json
import Trovato.Schema
import Trovato.EdgeCacheJson
import Trovato.PageCacheJson
import Trovato.GatherPagingJson
import Trovato.PermissionsJson
import Trovato.StagePublishJson

/-!
# `trovato_spec`: the model as an oracle

Reads one JSON `AccessFacts` per line on standard input and writes one JSON
`AccessDecision` per line, in serde's shape, by running
`Trovato.Access.decide_item_access`: the definition the theorems are
about. Every line is answered: one that does not parse (a blank line included)
with `{"error": "..."}`, so the differential test reports it instead of
hanging. Each answer is flushed
at once, so a caller may write a case and read its answer in turn.

`trovato_spec --edge-cache` reads one edge cache `Input` per line instead
and writes the `Output` of `Trovato.EdgeCache.layer`
(`Trovato.EdgeCacheJson`, B400h).

`trovato_spec --page-cache` reads one page cache run per line (the settings
and a list of steps) and writes the answer of every step of
`Trovato.PageCache.step` (`Trovato.PageCacheJson`, B400s).

`trovato_spec --paging` reads one Gather paging case per line and writes the
page `Trovato.GatherPaging.plan` returns; `trovato_spec --fields` reads one field
filter case and writes the row `Trovato.FieldFilter.filter_gather_row` leaves
(`Trovato.GatherPagingJson`, B400b).

`trovato_spec --permissions` reads one permission case per line and writes what
`Trovato.Permissions` says of it; `trovato_spec --access-principal` reads a
principal, role grants and access facts and writes the decision of
`Trovato.Access.decide`, the access rule asking the permission model
(`Trovato.PermissionsJson`, B400c).

`trovato_spec --publish` reads a stage publish snapshot and a resolution per
line and writes the plan of `Trovato.StagePublish.plan_publish`
(`Trovato.StagePublishJson`, B400f).

`trovato_spec --schema` prints `Trovato.Schema.schema` instead.

`trovato_spec --echo` decodes each line as `AccessFacts` and writes back
`toJson` of the decoded facts, without running the decision. The echo
differential test compares that answer with serde's output, which ties the
Lean encoder, and so the proven round trip, to serde's shape.
-/

open Lean (Json toJson fromJson?)
open Trovato.Json

/-- Answer one line of input. -/
def answer (echo : Bool) (line : String) : String :=
  match Json.parse line >>= fromJson? with
  | .ok facts => (if echo then toJson facts else toJson (Trovato.Access.decide_item_access facts)).compress
  | .error e => (Json.mkObj [("error", Json.str e)]).compress

partial def loop (answer : String → String) (stdin : IO.FS.Stream) (stdout : IO.FS.Stream) : IO Unit := do
  let line ← stdin.getLine
  if line.isEmpty then return
  -- Every line gets an answer, a blank one too (an error), so a caller
  -- that writes a line and waits for its answer never waits forever.
  stdout.putStrLn (answer line.trimAsciiEnd.toString)
  stdout.flush
  loop answer stdin stdout

def main (args : List String) : IO UInt32 := do
  match args with
  | ["--schema"] =>
    for l in Trovato.Schema.schema do IO.println l
    return 0
  | [] | ["--echo"] =>
    loop (answer (args == ["--echo"])) (← IO.getStdin) (← IO.getStdout)
    return 0
  | ["--paging"] =>
    loop (Trovato.GatherPagingJson.answer Trovato.GatherPagingJson.pagingAnswer) (← IO.getStdin) (← IO.getStdout)
    return 0
  | ["--fields"] =>
    loop (Trovato.GatherPagingJson.answer Trovato.GatherPagingJson.fieldsAnswer) (← IO.getStdin) (← IO.getStdout)
    return 0
  | ["--permissions"] =>
    loop (Trovato.PermissionsJson.answer Trovato.PermissionsJson.permissionsAnswer) (← IO.getStdin) (← IO.getStdout)
    return 0
  | ["--access-principal"] =>
    loop (Trovato.PermissionsJson.answer Trovato.PermissionsJson.accessAnswer) (← IO.getStdin) (← IO.getStdout)
    return 0
  | ["--edge-cache"] =>
    loop Trovato.EdgeCacheJson.answer (← IO.getStdin) (← IO.getStdout)
    return 0
  | ["--page-cache"] =>
    loop Trovato.PageCacheJson.answer (← IO.getStdin) (← IO.getStdout)
    return 0
  | ["--publish"] =>
    loop Trovato.StagePublishJson.answer (← IO.getStdin) (← IO.getStdout)
    return 0
  | _ =>
    IO.eprintln "usage: trovato_spec [--schema | --echo | --edge-cache | --page-cache | --paging | --fields | --permissions | --access-principal | --publish]  (facts on stdin, one JSON object a line)"
    return 2
