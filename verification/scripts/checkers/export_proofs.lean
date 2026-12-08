import Lean
import Trovato

/-! Print every theorem belonging to the project, including generated theorems.
The exporter follows their transitive dependencies. -/

open Lean Elab Command

#eval show CommandElabM Unit from do
  let env ← getEnv
  let names := env.constants.toList.filterMap fun (n, ci) => do
    let .thmInfo _ := ci | none
    let idx ← env.getModuleIdxFor? n
    guard ((`Trovato).isPrefixOf env.header.moduleNames[idx.toNat]!)
    pure n
  if names.isEmpty then throwError "no project theorems to export"
  for n in names do IO.println (toString n)
