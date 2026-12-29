import Lean.Data.Json
import Trovato.StagePublish

/-!
# The JSON shape of the stage publish oracle (B400f)

`trovato_spec --publish` reads one case a line, as the differential test
(`crates/kernel/tests/stage_publish_lean_differential_test.rs`) writes it:

    {"snapshot": <PublishSnapshot>, "resolution": <ConflictResolution>}

both as serde writes them, and writes the plan `Trovato.StagePublish.plan_publish`
gives, as serde writes a `PublishPlan` but without the labels of the
conflicts, which the model leaves out:

    {"outcome": "writes", "conflicts": [...], "steps": [...]}
-/

namespace Trovato.StagePublishJson

open Lean (Json FromJson fromJson? toJson)
open Trovato.StagePublish

/-- Decode a UUID. -/
def uuid (j : Json) : Except String Uuid := do
  let text ← j.getStr?
  match parseUuid text.toList with
  | some id => return id
  | none => throw s!"not a UUID: {text}"

/-- A field that may be missing or null. -/
def optional {α : Type} (f : Json → Except String α) (j : Json) (key : String) :
    Except String (Option α) :=
  match j.getObjValD key with
  | .null => return none
  | v => some <$> f v

/-- A list field; a missing one is empty, as serde reads it. -/
def list {α : Type} (f : Json → Except String α) (j : Json) (key : String) :
    Except String (List α) :=
  match j.getObjValD key with
  | .null => return []
  | v => do (← v.getArr?).toList.mapM f

def id (j : Json) (key : String) : Except String Uuid := do uuid (← j.getObjVal? key)
def text (j : Json) (key : String) : Except String String := do (← j.getObjVal? key).getStr?
def int (j : Json) (key : String) : Except String Int := do (← j.getObjVal? key).getInt?

def stagedConfig (j : Json) : Except String StagedConfig :=
  return ⟨← text j "entity_type", ← text j "entity_id", ← optional Json.getInt? j "staged_at"⟩

def stagedItem (j : Json) : Except String StagedItem :=
  return ⟨← id j "id", ← id j "group", ← int j "staged_at"⟩

def stagedAlias (j : Json) : Except String StagedAlias :=
  return ⟨← id j "id", ← text j "alias", ← text j "language", ← text j "source",
    ← optional uuid j "tenant"⟩

def stagedMenuLink (j : Json) : Except String StagedMenuLink :=
  return ⟨← id j "id", ← text j "path", ← optional uuid j "parent", ← optional uuid j "tenant"⟩

def parentLink (j : Json) : Except String ParentLink :=
  return ⟨← id j "id", ← optional uuid j "parent", ← (← j.getObjVal? "live").getBool?⟩

def deletion (j : Json) : Except String Deletion := do
  match ← text j "kind" with
  | "item" => return .Item (← id j "id") (← int j "deleted_at") (← optional uuid j "base")
  | "url_alias" => return .UrlAlias (← id j "id") (← optional Json.getStr? j "base")
  | "menu_link" => return .MenuLink (← id j "id") (← optional Json.getStr? j "base")
  | "other" => return .Other (← text j "entity_type") (← text j "entity_id")
  | k => throw s!"unknown deletion kind {k}"

def liveItem (j : Json) : Except String LiveItem :=
  return ⟨← id j "id", ← id j "group", ← int j "changed"⟩

def liveAlias (j : Json) : Except String LiveAlias :=
  return ⟨← id j "id", ← text j "alias", ← text j "source", ← optional uuid j "tenant"⟩

def liveMenuLink (j : Json) : Except String LiveMenuLink :=
  return ⟨← id j "id", ← text j "path", ← optional uuid j "tenant"⟩

def liveConfig (j : Json) : Except String LiveConfig :=
  return ⟨← text j "entity_type", ← text j "entity_id", ← int j "changed"⟩

def liveCurrent (j : Json) : Except String LiveCurrent :=
  return ⟨← id j "item", ← optional uuid j "revision"⟩

def liveRow (j : Json) : Except String LiveRow :=
  return ⟨← text j "entity_type", ← id j "id", ← text j "version", ← text j "label",
    ← int j "changed", ← optional uuid j "tenant"⟩

def liveState (j : Json) : Except String LiveState :=
  return { items := ← list liveItem j "items", aliases := ← list liveAlias j "aliases"
           menu_links := ← list liveMenuLink j "menu_links", config := ← list liveConfig j "config"
           current := ← list liveCurrent j "current", rows := ← list liveRow j "rows" }

def otherTouch (j : Json) : Except String OtherTouch := do
  match ← text j "kind" with
  | "item_group" => return .ItemGroup (← id j "group")
  | "alias" => return .Alias (← text j "alias") (← text j "language")
  | "config" => return .Config (← text j "entity_type") (← text j "entity_id")
  | k => throw s!"unknown touch {k}"

def otherStageTouch (j : Json) : Except String OtherStageTouch :=
  return ⟨← id j "stage_id", ← otherTouch (← j.getObjVal? "touch")⟩

def pendingRevision (j : Json) : Except String PendingRevision :=
  return ⟨← id j "item", ← id j "group", ← id j "revision", ← optional uuid j "base",
    ← int j "staged_at"⟩

/-- `since_deletion` is written only when it holds. -/
def hostedTranslation (j : Json) : Except String HostedTranslation :=
  return ⟨← id j "original", (← optional Json.getBool? j "since_deletion").getD false⟩

def snapshot (j : Json) : Except String PublishSnapshot :=
  return { stage_id := ← id j "stage_id", config := ← list stagedConfig j "config"
           categories := ← list (text · "id") j "categories", items := ← list stagedItem j "items"
           aliases := ← list stagedAlias j "aliases", menu_links := ← list stagedMenuLink j "menu_links"
           deletions := ← list deletion j "deletions", live := ← liveState (← j.getObjVal? "live")
           other_stages := ← list otherStageTouch j "other_stages"
           revisions := ← list pendingRevision j "revisions", parents := ← list parentLink j "parents"
           translations := ← list hostedTranslation j "translations" }

def choice (j : Json) : Except String Resolution := do
  match ← j.getStr? with
  | "skip" => return .Skip
  | "overwrite" => return .Overwrite
  | k => throw s!"unknown resolution {k}"

def resolution (j : Json) : Except String ConflictResolution := do
  match j with
  | .str "cancel" => return .Cancel
  | .str "skip_all" => return .SkipAll
  | .str "overwrite_all" => return .OverwriteAll
  | _ =>
    let choices ← (← j.getObjVal? "per_entity").getObj?
    return .PerEntity (← choices.toList.mapM fun (k, v) => return (k, ← choice v))

def uuidJson (id : Uuid) : Json := .str (uuidText id)

def conflictTypeJson : ConflictType → Json
  | .CrossStage others => Json.mkObj
      [("kind", "cross_stage"), ("other_stages", toJson (others.map uuidJson))]
  | .LiveModified staged_at live_changed => Json.mkObj
      [("kind", "live_modified"), ("staged_at", toJson staged_at),
        ("live_changed", toJson live_changed)]
  | .MissingTarget target => Json.mkObj [("kind", "missing_target"), ("target", target)]
  | .NeededBySkipped rows => Json.mkObj [("kind", "needed_by_skipped"), ("rows", toJson rows)]

def conflictJson (c : ConflictInfo) : Json := Json.mkObj
  [("entity_type", c.entity_type), ("entity_id", c.entity_id),
    ("conflict_type", conflictTypeJson c.conflict_type)]

def stepJson : PublishStep → Json
  | .PublishConfig t id => Json.mkObj
      [("step", "publish_config"), ("entity_type", t), ("entity_id", id)]
  | .PublishCategory id => Json.mkObj [("step", "publish_category"), ("id", id)]
  | .MoveItem id => Json.mkObj [("step", "move_item"), ("id", uuidJson id)]
  | .DeleteItem id => Json.mkObj [("step", "delete_item"), ("id", uuidJson id)]
  | .DeleteAlias id => Json.mkObj [("step", "delete_alias"), ("id", uuidJson id)]
  | .DeleteMenuLink id => Json.mkObj [("step", "delete_menu_link"), ("id", uuidJson id)]
  | .MoveAlias id => Json.mkObj [("step", "move_alias"), ("id", uuidJson id)]
  | .MoveMenuLink id => Json.mkObj [("step", "move_menu_link"), ("id", uuidJson id)]
  | .DiscardDeletion t id => Json.mkObj
      [("step", "discard_deletion"), ("entity_type", t), ("entity_id", id)]
  | .PublishRevision item revision => Json.mkObj
      [("step", "publish_revision"), ("item", uuidJson item), ("revision", uuidJson revision)]

def planJson : PublishPlan → Json
  | .Cancelled conflicts => Json.mkObj
      [("outcome", "cancelled"), ("conflicts", toJson (conflicts.map conflictJson))]
  | .Writes conflicts steps => Json.mkObj
      [("outcome", "writes"), ("conflicts", toJson (conflicts.map conflictJson)),
        ("steps", toJson (steps.map stepJson))]

/-- Answer one line, an error as `{"error": ...}`. -/
def answer (line : String) : String :=
  let plan : Except String Json := do
    let j ← Json.parse line
    let s ← snapshot (← j.getObjVal? "snapshot")
    let r ← resolution (← j.getObjVal? "resolution")
    return planJson (plan_publish s r)
  match plan with
  | .ok out => out.compress
  | .error e => (Json.mkObj [("error", Json.str e)]).compress

end Trovato.StagePublishJson
