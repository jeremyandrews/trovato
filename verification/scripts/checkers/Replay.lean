import UpstreamChecker

/-! Replay modules sequentially using the checker bundled with the pinned Lean release. -/

open Lean

unsafe def main (args : List String) : IO Unit := do
  let [name] := args | throw <| IO.userError "expected one module"
  initSearchPath (← findSysroot)
  let mod := name.toName
  let file ← findOLean mod
  let privateFile := OLeanLevel.private.adjustFileName file
  let mut files := #[file]
  if ← privateFile.pathExists then
    files := files ++ #[OLeanLevel.server.adjustFileName file, privateFile]
  let parts ← readModuleDataParts files
  let some (data, _) := parts.back? | throw <| IO.userError s!"empty module {mod}"
  IO.println s!"Replaying {mod} ({data.constNames.size} declarations)"
  replayFromImports mod
