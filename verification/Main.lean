import Trovato.Access
import Trovato.Json
import Trovato.Schema

/-!
# `trovato_spec`: the model as an oracle

Reads one JSON `AccessFacts` per line on standard input and writes one JSON
`AccessDecision` per line, in serde's shape, by running
`Trovato.Access.decide_item_access`: the definition the theorems are
about. Every line is answered: one that does not parse (a blank line included)
with `{"error": "..."}`, so the differential test reports it instead of
hanging. Each answer is flushed
at once, so a caller may write a case and read its answer in turn.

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

partial def loop (echo : Bool) (stdin : IO.FS.Stream) (stdout : IO.FS.Stream) : IO Unit := do
  let line ← stdin.getLine
  if line.isEmpty then return
  -- Every line gets an answer, a blank one too (an error), so a caller
  -- that writes a line and waits for its answer never waits forever.
  stdout.putStrLn (answer echo line.trimAsciiEnd.toString)
  stdout.flush
  loop echo stdin stdout

def main (args : List String) : IO UInt32 := do
  match args with
  | ["--schema"] =>
    for l in Trovato.Schema.schema do IO.println l
    return 0
  | [] | ["--echo"] =>
    loop (args == ["--echo"]) (← IO.getStdin) (← IO.getStdout)
    return 0
  | _ =>
    IO.eprintln "usage: trovato_spec [--schema | --echo]  (facts on stdin, one JSON object a line)"
    return 2
