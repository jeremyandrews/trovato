import Trovato.JsonTheorems
import Lean
import Trovato.AccessTheorems
import Trovato.EdgeCacheTheorems
import Trovato.PageCacheTheorems
import Trovato.GatherPagingTheorems
import Trovato.FieldFilterTheorems
import Trovato.PermissionsTheorems
import Trovato.StagePublishReferences
import Trovato.Main

/-!
# Proof hygiene

Prints the axioms each theorem in `Trovato.JsonTheorems`,
`Trovato.AccessTheorems`, `Trovato.EdgeCacheTheorems`, `Trovato.PageCacheTheorems`, `Trovato.GatherPagingTheorems`,
`Trovato.FieldFilterTheorems`, `Trovato.PermissionsTheorems`, `Trovato.StagePublishTheorems`,
`Trovato.StagePublishReferences`, the composed `Trovato.Main` and
the models' own `Trovato.Access`, `Trovato.EdgeCache`, `Trovato.PageCache`, `Trovato.GatherPaging`,
`Trovato.FieldFilter`, `Trovato.Permissions` and `Trovato.StagePublish` depends on, and fails if any depends on
`sorryAx` or on an axiom other than `propext`, `Classical.choice` and
`Quot.sound`. `native_decide` would show up here as `Lean.ofReduceBool`.
Run it after `lake build`:

    lake env lean scripts/check_axioms.lean

The theorems are found by module, so a new theorem is checked without
being listed here.
-/

open Lean Elab Command

def allowedAxioms : List Name := [``propext, ``Classical.choice, ``Quot.sound]

def checkedModules : List Name :=
  [`Trovato.JsonTheorems, `Trovato.AccessTheorems, `Trovato.Access, `Trovato.EdgeCacheTheorems,
    `Trovato.EdgeCache, `Trovato.PageCacheTheorems, `Trovato.PageCache,
    `Trovato.GatherPagingTheorems, `Trovato.GatherPaging,
    `Trovato.FieldFilterTheorems, `Trovato.FieldFilter, `Trovato.PermissionsTheorems,
    `Trovato.Permissions, `Trovato.StagePublishTheorems, `Trovato.StagePublishReferences,
    `Trovato.StagePublish, `Trovato.Main]

#eval show CommandElabM Unit from do
  let env ← getEnv
  let mut count : Nat := 0
  let mut bad : Array String := #[]
  let mods := checkedModules.filterMap env.getModuleIdx?
  unless mods.length == checkedModules.length do
    throwError "a checked module is not imported"
  let names := env.constants.toList.filterMap fun (n, c) =>
    match c, env.getModuleIdxFor? n with
    | .thmInfo _, some idx => if mods.contains idx && !n.isInternal then some n else none
    | _, _ => none
  let names := names.toArray.qsort (fun a b => a.toString < b.toString)
  for n in names do
    let axioms ← liftCoreM (collectAxioms n)
    let axioms := axioms.qsort (fun a b => a.toString < b.toString)
    -- Every theorem is checked; those written in the source are listed.
    if (← liftCoreM (findDeclarationRanges? n)).isSome then
      logInfo m!"{n}: {axioms.toList}"
      count := count + 1
    for a in axioms do
      unless allowedAxioms.contains a do
        bad := bad.push s!"{n} depends on {a}"
  if count == 0 then throwError "no theorems found"
  unless bad.isEmpty do
    throwError "axiom check failed:\n{"\n".intercalate bad.toList}"
  logInfo m!"axiom check passed: {count} written theorems (and the generated equation lemmas), only {allowedAxioms}"
