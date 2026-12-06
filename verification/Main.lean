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
-/

open Lean (Json toJson fromJson?)
open Trovato.Json

/-- Answer one line of input. -/
def answer (line : String) : String :=
  match Json.parse line >>= fromJson? with
  | .ok facts => (toJson (Trovato.Access.decide_item_access facts)).compress
  | .error e => (Json.mkObj [("error", Json.str e)]).compress

partial def loop (stdin : IO.FS.Stream) (stdout : IO.FS.Stream) : IO Unit := do
  let line ← stdin.getLine
  if line.isEmpty then return
  -- Every line gets an answer, a blank one too (an error), so a caller
  -- that writes a line and waits for its answer never waits forever.
  stdout.putStrLn (answer line.trimAsciiEnd.toString)
  stdout.flush
  loop stdin stdout

def main (args : List String) : IO UInt32 := do
  match args with
  | ["--schema"] =>
    for l in Trovato.Schema.schema do IO.println l
    return 0
  | [] =>
    loop (← IO.getStdin) (← IO.getStdout)
    return 0
  | _ =>
    IO.eprintln "usage: trovato_spec [--schema]  (facts on stdin, one JSON object a line)"
    return 2
