/-!
# The stage publish plan

A model of `crates/kernel/src/stage/plan.rs` (B429, B441, B432, B400f),
written to be read beside it: every structure mirrors the Rust type of the same
name and every definition the Rust function of the same name, step for step.
`plan_publish` turns a snapshot of what a stage and Live hold, and the editor's
resolution, into the conflicts and the ordered writes of the publish.
The second half models what carries the plan out: `apply` runs the steps of
`execute_steps` (`crates/kernel/src/stage/execute.rs`) over a database of items,
aliases and menu links.

What differs from the Rust, on purpose:

- A `Uuid` is its 128 bit number, which orders as the Rust orders a `Uuid`.
- A `BTreeSet` is the list of its elements in order without repeats
  (`ordered`), or, where the Rust only asks membership of it, any list. A
  `HashMap` built from rows is a search for the last row with the key
  (`lastWhere`), as a later row replaces an earlier one.
- Titles and labels, which only the report shows, are left out. The label of a
  `LiveRow` is kept: the plan reads the path of a Live alias from it.

The theorems are in `Trovato/StagePublishTheorems.lean`; the oracle the
differential test runs (`trovato_spec --publish`) calls `plan_publish` below.
-/

namespace Trovato.StagePublish

/-- A `Uuid`, as its 128 bit number. -/
abbrev Uuid := Nat

/-! ## Text of ids and paths -/

/-- One lower case hex digit. -/
def hexChar (d : Nat) : Char := "0123456789abcdef".toList.getD d '0'

/-- The 8 lower case hex digits of a 32 bit word. -/
def hexWord (n : Nat) : List Char :=
  [n / 268435456, n / 16777216, n / 1048576, n / 65536, n / 4096, n / 256, n / 16, n].map
    fun d => hexChar (d % 16)

/-- `Uuid::simple`: the 32 lower case hex digits, word by word. -/
def simple (id : Uuid) : List Char :=
  hexWord (id / 2 ^ 96) ++ hexWord (id / 2 ^ 64 % 2 ^ 32) ++ hexWord (id / 2 ^ 32 % 2 ^ 32)
    ++ hexWord (id % 2 ^ 32)

/-- `Uuid::hyphenated`: the digits in groups of 8, 4, 4, 4 and 12. -/
def hyphenated (id : Uuid) : List Char :=
  let h := simple id
  h.take 8 ++ '-' :: (h.drop 8).take 4 ++ '-' :: (h.drop 12).take 4 ++ '-' :: (h.drop 16).take 4
    ++ '-' :: h.drop 20

/-- `Uuid::to_string`. -/
def uuidText (id : Uuid) : String := String.ofList (hyphenated id)

/-- `/item/`, which every path of an item starts with. -/
def itemPrefix : List Char := "/item/".toList

/-- `item_paths`: every path `item_of_path` reads as item `id`. -/
def item_paths (id : Uuid) : List String :=
  [hyphenated id, (hyphenated id).map Char.toUpper, simple id, (simple id).map Char.toUpper].map
    fun form => String.ofList (itemPrefix ++ form)

/-- The value of a hex digit of either case. -/
def hexValue (c : Char) : Option Nat :=
  let i := "0123456789abcdef".toList.idxOf c.toLower
  if i < 16 then some i else none

/-- The number some hex digits spell. -/
def parseHex (cs : List Char) : Option Nat :=
  cs.foldl (fun acc c => do return (← acc) * 16 + (← hexValue c)) (some 0)

/-- The number 32 hex digits spell, hyphens left out: every form `item_paths`
writes is one, and `item_of_path` checks the form itself. -/
def parseUuid (cs : List Char) : Option Uuid :=
  let digits := cs.filter (· != '-')
  if digits.length == 32 then do
    let a ← parseHex (digits.take 8)
    let b ← parseHex ((digits.drop 8).take 8)
    let c ← parseHex ((digits.drop 16).take 8)
    let d ← parseHex (digits.drop 24)
    return a * 2 ^ 96 + b * 2 ^ 64 + c * 2 ^ 32 + d
  else none

/-- `item_of_path`: the item a path points at. -/
def item_of_path (path : String) : Option Uuid :=
  if itemPrefix.isPrefixOf path.toList then
    match parseUuid (path.toList.drop itemPrefix.length) with
    | some id => if (item_paths id).contains path then some id else none
    | none => none
  else none

/-! ## Sets and maps -/

/-- Insert into an ordered list without repeats. -/
def insertOrdered {α : Type} [DecidableEq α] (lt : α → α → Bool) (x : α) : List α → List α
  | [] => [x]
  | y :: ys =>
    if x = y then y :: ys else if lt x y then x :: y :: ys else y :: insertOrdered lt x ys

/-- The elements of a list in order, without repeats: a `BTreeSet`. -/
def ordered {α : Type} [DecidableEq α] (lt : α → α → Bool) (l : List α) : List α :=
  l.foldr (insertOrdered lt) []

/-- A `BTreeSet<Uuid>`. -/
def sortIds (l : List Uuid) : List Uuid := ordered (fun a b => decide (a < b)) l

/-- The last row that `p` picks: the one a map keyed by row holds. -/
def lastWhere {α : Type} (p : α → Bool) (l : List α) : Option α := l.reverse.find? p

/-! ## The snapshot -/

/-- `StagedConfig`. -/
structure StagedConfig where
  entity_type : String
  entity_id : String
  staged_at : Option Int
  deriving Repr, DecidableEq, Inhabited

/-- `StagedItem`: an item created on the stage. -/
structure StagedItem where
  id : Uuid
  group : Uuid
  staged_at : Int
  deriving Repr, DecidableEq, Inhabited

/-- `StagedAlias`. -/
structure StagedAlias where
  id : Uuid
  alias : String
  language : String
  source : String
  tenant : Option Uuid
  deriving Repr, DecidableEq, Inhabited

/-- `StagedMenuLink`. -/
structure StagedMenuLink where
  id : Uuid
  path : String
  parent : Option Uuid
  tenant : Option Uuid
  deriving Repr, DecidableEq, Inhabited

/-- `ParentLink`: a menu link above a staged one that is not on the stage. -/
structure ParentLink where
  id : Uuid
  parent : Option Uuid
  live : Bool
  deriving Repr, DecidableEq, Inhabited

/-- `Deletion`: a deletion the stage recorded. -/
inductive Deletion where
  | Item (id : Uuid) (deleted_at : Int) (base : Option Uuid)
  | UrlAlias (id : Uuid) (base : Option String)
  | MenuLink (id : Uuid) (base : Option String)
  | Other (entity_type entity_id : String)
  deriving Repr, DecidableEq, Inhabited

/-- `LiveItem`. -/
structure LiveItem where
  id : Uuid
  group : Uuid
  changed : Int
  deriving Repr, DecidableEq, Inhabited

/-- `LiveAlias`: a Live alias of an item the stage deletes. -/
structure LiveAlias where
  id : Uuid
  alias : String
  source : String
  tenant : Option Uuid
  deriving Repr, DecidableEq, Inhabited

/-- `LiveMenuLink`: a Live menu link to an item the stage deletes, or to the
path of one of its aliases. -/
structure LiveMenuLink where
  id : Uuid
  path : String
  tenant : Option Uuid
  deriving Repr, DecidableEq, Inhabited

/-- `LiveConfig`. -/
structure LiveConfig where
  entity_type : String
  entity_id : String
  changed : Int
  deriving Repr, DecidableEq, Inhabited

/-- `PendingRevision`: a revision of an existing item pending in the stage. -/
structure PendingRevision where
  item : Uuid
  group : Uuid
  revision : Uuid
  base : Option Uuid
  staged_at : Int
  deriving Repr, DecidableEq, Inhabited

/-- `LiveCurrent`: the current revision of a Live item. -/
structure LiveCurrent where
  item : Uuid
  revision : Option Uuid
  deriving Repr, DecidableEq, Inhabited

/-- `LiveRow`: the Live row a based alias or menu link deletion names. -/
structure LiveRow where
  entity_type : String
  id : Uuid
  version : String
  label : String
  changed : Int
  tenant : Option Uuid
  deriving Repr, DecidableEq, Inhabited

/-- `LiveState`. -/
structure LiveState where
  items : List LiveItem := []
  aliases : List LiveAlias := []
  menu_links : List LiveMenuLink := []
  config : List LiveConfig := []
  current : List LiveCurrent := []
  rows : List LiveRow := []
  deriving Repr, DecidableEq, Inhabited

/-- `OtherTouch`: one thing another stage holds. -/
inductive OtherTouch where
  | ItemGroup (group : Uuid)
  | Alias (alias language : String)
  | Config (entity_type entity_id : String)
  deriving Repr, DecidableEq, Inhabited

/-- `OtherStageTouch`. -/
structure OtherStageTouch where
  stage_id : Uuid
  touch : OtherTouch
  deriving Repr, DecidableEq, Inhabited

/-- `HostedTranslation`: a translation that goes where the item it is of goes. Of
its columns the plan reads the item's id and whether the translation was added
or changed after the stage recorded that item's deletion. -/
structure HostedTranslation where
  original : Uuid
  since_deletion : Bool
  deriving Repr, DecidableEq, Inhabited

/-- `PublishSnapshot`: everything the publish decision depends on. -/
structure PublishSnapshot where
  stage_id : Uuid
  config : List StagedConfig := []
  categories : List String := []
  items : List StagedItem := []
  aliases : List StagedAlias := []
  menu_links : List StagedMenuLink := []
  deletions : List Deletion := []
  live : LiveState := {}
  other_stages : List OtherStageTouch := []
  revisions : List PendingRevision := []
  parents : List ParentLink := []
  translations : List HostedTranslation := []
  deriving Repr, DecidableEq, Inhabited

/-! ## Conflicts, resolutions and the plan -/

/-- `ConflictType`. -/
inductive ConflictType where
  | CrossStage (other_stages : List Uuid)
  | LiveModified (staged_at live_changed : Int)
  | MissingTarget (target : String)
  | NeededBySkipped (rows : List String)
  deriving Repr, DecidableEq, Inhabited

/-- What a conflict or a skip names: its entity type and id. -/
abbrev Key := String × String

/-- `ConflictInfo`, without its label. -/
structure ConflictInfo where
  entity_type : String
  entity_id : String
  conflict_type : ConflictType
  deriving Repr, DecidableEq, Inhabited

/-- The entity a conflict is about. -/
def ConflictInfo.key (c : ConflictInfo) : Key := (c.entity_type, c.entity_id)

/-- `Resolution`. -/
inductive Resolution where
  | Skip | Overwrite
  deriving Repr, DecidableEq, Inhabited

/-- `ConflictResolution`. -/
inductive ConflictResolution where
  | Cancel
  | SkipAll
  | OverwriteAll
  | PerEntity (choices : List (String × Resolution))
  deriving Repr, DecidableEq, Inhabited

/-- `ConflictResolution::resolution_for`. An entity the choices do not name is
skipped. -/
def ConflictResolution.resolution_for : ConflictResolution → Key → Option Resolution
  | .Cancel, _ => none
  | .SkipAll, _ => some .Skip
  | .OverwriteAll, _ => some .Overwrite
  | .PerEntity choices, (t, id) => some ((choices.lookup (t ++ ":" ++ id)).getD .Skip)

/-- `PublishPhase`, as its place in the order. -/
def configPhase : Nat := 0
/-- `PublishPhase::Categories`. -/
def categoryPhase : Nat := 1
/-- `PublishPhase::Items`. -/
def itemPhase : Nat := 2
/-- `PublishPhase::Dependents`. -/
def dependentPhase : Nat := 3

/-- `PublishStep`: one write of a publish. -/
inductive PublishStep where
  | PublishConfig (entity_type entity_id : String)
  | PublishCategory (id : String)
  | MoveItem (id : Uuid)
  | DeleteItem (id : Uuid)
  | DeleteAlias (id : Uuid)
  | DeleteMenuLink (id : Uuid)
  | MoveAlias (id : Uuid)
  | MoveMenuLink (id : Uuid)
  | DiscardDeletion (entity_type entity_id : String)
  | PublishRevision (item revision : Uuid)
  deriving Repr, DecidableEq, Inhabited

/-- `PublishStep::phase`. -/
def PublishStep.phase : PublishStep → Nat
  | .PublishConfig .. => configPhase
  | .PublishCategory _ => categoryPhase
  | .MoveItem _ | .DeleteItem _ | .PublishRevision .. => itemPhase
  | _ => dependentPhase

/-- `PublishPlan`. -/
inductive PublishPlan where
  | Cancelled (conflicts : List ConflictInfo)
  | Writes (conflicts : List ConflictInfo) (steps : List PublishStep)
  deriving Repr, DecidableEq, Inhabited

/-- `PublishPlan::conflicts`. -/
def PublishPlan.conflicts : PublishPlan → List ConflictInfo
  | .Cancelled cs => cs
  | .Writes cs _ => cs

/-- `PublishPlan::steps`: none when cancelled. -/
def PublishPlan.steps : PublishPlan → List PublishStep
  | .Cancelled _ => []
  | .Writes _ steps => steps

/-- `ITEM`. -/
def ITEM : String := "item"
/-- `URL_ALIAS`. -/
def URL_ALIAS : String := "url_alias"
/-- `MENU_LINK`. -/
def MENU_LINK : String := "menu_link"

/-- The key of a row named by its id. -/
def rowKey (entity : String) (id : Uuid) : Key := (entity, uuidText id)

/-! ## References -/

/-- `same_site`: two rows are on one site, or one does not say. -/
def same_site (a b : Option Uuid) : Bool := a.isNone || b.isNone || a == b

/-- `through_alias`: whether a menu link with this path can lead through an
alias. The path of an item is served as that item. -/
def through_alias (path : String) : Bool := (item_of_path path).isNone

/-- Whether `path` names an item of `ids`. -/
def pointsInto (ids : List Uuid) (path : String) : Bool :=
  match item_of_path path with
  | some id => ids.contains id
  | none => false

/-- The items the stage deletes (`item_deletions`). -/
def item_deletions (s : PublishSnapshot) : List Uuid :=
  s.deletions.filterMap fun
    | .Item id _ _ => some id
    | _ => none

/-- An alias of an item, on either side: its id, site and path. -/
structure AliasRef where
  id : Uuid
  tenant : Option Uuid
  alias : String
  deriving Repr, DecidableEq, Inhabited

/-- `alias_skipped`: a staged alias is skipped by its path. -/
def alias_skipped (skipped : List Key) (alias : String) : Bool := skipped.contains (URL_ALIAS, alias)

/-- `item_skipped`. -/
def item_skipped (skipped : List Key) (id : Uuid) : Bool := skipped.contains (rowKey ITEM id)

/-- `menu_link_skipped`. -/
def menu_link_skipped (skipped : List Key) (id : Uuid) : Bool :=
  skipped.contains (rowKey MENU_LINK id)

/-- The aliases `cascade_of_deletions` takes: the Live ones of a deleted item,
and its staged ones that are not skipped. -/
def cascade_aliases (s : PublishSnapshot) (skipped : List Key) (deleted : List Uuid) :
    List AliasRef :=
  (s.live.aliases.filter fun a => pointsInto deleted a.source).map
      (fun a => ⟨a.id, a.tenant, a.alias⟩)
    ++ (s.aliases.filter fun a => pointsInto deleted a.source && !alias_skipped skipped a.alias).map
      (fun a => ⟨a.id, a.tenant, a.alias⟩)

/-- Whether a menu link goes with the deleted items: it links to one, or to the
path of one of their aliases on its site. -/
def link_taken (aliases : List AliasRef) (deleted : List Uuid) (path : String)
    (tenant : Option Uuid) : Bool :=
  pointsInto deleted path
    || (through_alias path && aliases.any fun a => a.alias == path && same_site a.tenant tenant)

/-- The menu links `cascade_of_deletions` takes. -/
def cascade_links (s : PublishSnapshot) (skipped : List Key) (deleted : List Uuid) : List Uuid :=
  let aliases := cascade_aliases s skipped deleted
  (s.live.menu_links.filter fun l => link_taken aliases deleted l.path l.tenant).map (·.id)
    ++ (s.menu_links.filter fun l =>
        !menu_link_skipped skipped l.id && link_taken aliases deleted l.path l.tenant).map (·.id)

/-! ## Detection -/

/-- `SnapshotIndex::other_stages_touching`: the other stages that touch
`touch`, in order. -/
def other_stages_touching (s : PublishSnapshot) (touch : OtherTouch) : List Uuid :=
  sortIds ((s.other_stages.filter fun o => o.stage_id != s.stage_id && o.touch == touch).map
    (·.stage_id))

/-- `SnapshotIndex::live_items`. -/
def live_item (s : PublishSnapshot) (id : Uuid) : Option LiveItem :=
  lastWhere (fun l => l.id == id) s.live.items

/-- `SnapshotIndex::live_current`: the current revision Live has, when the
snapshot knows it. -/
def live_current (s : PublishSnapshot) (id : Uuid) : Option LiveCurrent :=
  lastWhere (fun c => c.item == id) s.live.current

/-- `SnapshotIndex::live_config`: the newest Live change of a config entity. -/
def live_config (s : PublishSnapshot) (t id : String) : Option Int :=
  (s.live.config.filter fun l => l.entity_type == t && l.entity_id == id).foldl
    (fun acc l => some (match acc with | none => l.changed | some c => max c l.changed)) none

/-- A cross stage conflict when `others` names a stage. -/
def cross_stage (entity_type entity_id : String) (others : List Uuid) : Option ConflictInfo :=
  if others.isEmpty then none else some ⟨entity_type, entity_id, .CrossStage others⟩

/-- `config_cross_stage`. -/
def config_cross_stage (s : PublishSnapshot) : List ConflictInfo :=
  s.config.filterMap fun c =>
    cross_stage c.entity_type c.entity_id
      (other_stages_touching s (.Config c.entity_type c.entity_id))

/-- `config_live_modified`. -/
def config_live_modified (s : PublishSnapshot) : List ConflictInfo :=
  s.config.filterMap fun c =>
    match c.staged_at, live_config s c.entity_type c.entity_id with
    | some staged_at, some live_changed =>
      if live_changed > staged_at then
        some ⟨c.entity_type, c.entity_id, .LiveModified staged_at live_changed⟩
      else none
    | _, _ => none

/-- The order of alias keys: by path, then language. -/
def keyLt (a b : String × String) : Bool :=
  decide (a.1 < b.1) || (a.1 == b.1 && decide (a.2 < b.2))

/-- `alias_cross_stage`: one conflict per path and language. -/
def alias_cross_stage (s : PublishSnapshot) : List ConflictInfo :=
  (ordered keyLt (s.aliases.map fun a => (a.alias, a.language))).filterMap fun (alias, language) =>
    cross_stage URL_ALIAS alias (other_stages_touching s (.Alias alias language))

/-- `item_cross_stage`: staged items, then deleted ones on Live. -/
def item_cross_stage (s : PublishSnapshot) : List ConflictInfo :=
  (s.items.filterMap fun i =>
      cross_stage ITEM (uuidText i.id) (other_stages_touching s (.ItemGroup i.group)))
    ++ (item_deletions s).filterMap fun id =>
      match live_item s id with
      | some l => cross_stage ITEM (uuidText id) (other_stages_touching s (.ItemGroup l.group))
      | none => none

/-- The version the stage recorded for the alias or menu link deletion it holds
of this row, if it is a based one. -/
def based_deletion : Deletion → Option (String × Uuid × String)
  | .UrlAlias id (some b) => some (URL_ALIAS, id, b)
  | .MenuLink id (some b) => some (MENU_LINK, id, b)
  | _ => none

/-- `modified_rows`: whether a based deletion names this row and its Live row is
of another version. -/
def row_modified (s : PublishSnapshot) (entity : String) (id : Uuid) : Bool :=
  s.deletions.any fun d =>
    match based_deletion d with
    | some (e, i, b) =>
      e == entity && i == id &&
        match lastWhere (fun r => r.entity_type == entity && r.id == id) s.live.rows with
        | some r => r.version != b
        | none => false
    | none => false

/-- Whether a based deletion of this row holds it as it was. -/
def kept_as_was (s : PublishSnapshot) (entity : String) (id : Uuid) : Bool :=
  (s.deletions.any fun d =>
    match based_deletion d with
    | some (e, i, _) => e == entity && i == id
    | none => false) && !row_modified s entity id

/-- `based_dependents_changed`: deleting item `id` would take a Live alias or
menu link the stage does not delete as it was. -/
def based_dependents_changed (s : PublishSnapshot) (id : Uuid) : Bool :=
  ((cascade_aliases s [] [id]).any fun a =>
      !(s.aliases.any fun b => b.id == a.id) && !kept_as_was s URL_ALIAS a.id)
    || (cascade_links s [] [id]).any fun l =>
      !(s.menu_links.any fun m => m.id == l) && !kept_as_was s MENU_LINK l

/-- `translated_since`: deleting item `id` would take a translation added or
changed after the deletion was recorded. -/
def translated_since (s : PublishSnapshot) (id : Uuid) : Bool :=
  s.translations.any fun t => t.original == id && t.since_deletion

/-- Whether a deleted item itself, or an alias or menu link that goes with it,
changed on Live since: by revision ids when the deletion names the revision it
was recorded against, else by time. -/
def item_itself_modified (s : PublishSnapshot) (id : Uuid) (deleted_at : Int)
    (base : Option Uuid) : Bool :=
  match live_item s id, base with
  | some _, some b =>
    (match live_current s id with
      | none => true
      | some c => c.revision != some b)
    || based_dependents_changed s id
  | none, some _ => based_dependents_changed s id
  | some l, none => decide (l.changed ≥ deleted_at)
  | none, none => false

/-- Whether a deleted item changed on Live since (`modified` in
`item_live_modified`): it did, or one of its translations. -/
def item_modified (s : PublishSnapshot) (id : Uuid) (deleted_at : Int) (base : Option Uuid) : Bool :=
  item_itself_modified s id deleted_at base || translated_since s id

/-- `item_live_modified`: deleted items changed on Live since. -/
def item_live_modified (s : PublishSnapshot) : List ConflictInfo :=
  s.deletions.filterMap fun
    | .Item id deleted_at base =>
      if item_modified s id deleted_at base then
        some ⟨ITEM, uuidText id,
          .LiveModified deleted_at (((live_item s id).map (·.changed)).getD 0)⟩
      else none
    | _ => none

/-- `row_live_modified`: the changed rows, each keyed by its id. -/
def row_live_modified (s : PublishSnapshot) : List ConflictInfo :=
  (s.live.rows.filter fun r => row_modified s r.entity_type r.id).map fun r =>
    ⟨r.entity_type, uuidText r.id, .LiveModified 0 r.changed⟩

/-- `revision_cross_stage`. -/
def revision_cross_stage (s : PublishSnapshot) : List ConflictInfo :=
  s.revisions.filterMap fun r =>
    cross_stage ITEM (uuidText r.item) (other_stages_touching s (.ItemGroup r.group))

/-- `revision_live_modified`: Live's current revision is not the one the stage
started from. -/
def revision_live_modified (s : PublishSnapshot) : List ConflictInfo :=
  s.revisions.filterMap fun r =>
    match live_current s r.item with
    | some c =>
      if c.revision != r.base then
        some ⟨ITEM, uuidText r.item,
          .LiveModified r.staged_at (((live_item s r.item).map (·.changed)).getD 0)⟩
      else none
    | none => none

/-- `revision_missing`: pending revisions of items not on Live. -/
def revision_missing (s : PublishSnapshot) : List ConflictInfo :=
  (s.revisions.filter fun r => (live_item s r.item).isNone).map fun r =>
    ⟨ITEM, uuidText r.item, .MissingTarget ("/item/" ++ uuidText r.item)⟩

/-- `detect_conflicts`: every conflict the snapshot shows, before any
resolution. -/
def detect_conflicts (s : PublishSnapshot) : List ConflictInfo :=
  config_cross_stage s ++ config_live_modified s ++ alias_cross_stage s ++ item_cross_stage s
    ++ item_live_modified s ++ row_live_modified s ++ revision_cross_stage s
    ++ revision_live_modified s ++ revision_missing s

/-! ## Resolution -/

/-- `skipped_entities`: the conflicted entities the resolution skips. -/
def skipped_entities (conflicts : List ConflictInfo) (r : ConflictResolution) : List Key :=
  (conflicts.filter fun c => r.resolution_for c.key == some .Skip).map (·.key)

/-- The Live rows a skip keeps that deleting `item` would take, named as the
report names them. -/
def needed_rows (s : PublishSnapshot) (skipped : List Key) (item : Uuid) : List String :=
  let aliases := (cascade_aliases s skipped [item]).map (·.id)
  let links := cascade_links s skipped [item]
  (sortIds (aliases.filter fun id =>
      (s.live.aliases.any fun a => a.id == id) && skipped.contains (rowKey URL_ALIAS id))).map
      (fun id => URL_ALIAS ++ ":" ++ uuidText id)
    ++ (sortIds (links.filter fun id =>
      (s.live.menu_links.any fun l => l.id == id) && skipped.contains (rowKey MENU_LINK id))).map
      (fun id => MENU_LINK ++ ":" ++ uuidText id)

/-- `needed_by_skipped`: the item deletions held back because a skipped Live
row needs the item. -/
def needed_by_skipped (s : PublishSnapshot) (skipped : List Key) : List ConflictInfo :=
  (sortIds (item_deletions s)).filterMap fun item =>
    let rows := needed_rows s skipped item
    if rows.isEmpty then none else some ⟨ITEM, uuidText item, .NeededBySkipped rows⟩

/-! ## Items phase -/

/-- `ItemsPlan`. -/
structure ItemsPlan where
  steps : List PublishStep
  moved : List Uuid
  deleted : List Uuid
  deriving Repr, Inhabited

/-- The items the plan moves: every staged one that is not skipped. -/
def moved_items (s : PublishSnapshot) (skipped : List Key) : List Uuid :=
  sortIds ((s.items.map (·.id)).filter fun id => !item_skipped skipped id)

/-- The items the plan deletes: every recorded deletion that is not skipped. -/
def deleted_items (s : PublishSnapshot) (skipped : List Key) : List Uuid :=
  sortIds ((item_deletions s).filter fun id => !item_skipped skipped id)

/-- The pending revisions the plan publishes: not skipped, onto an item on Live
that the plan does not delete. -/
def published_revisions (s : PublishSnapshot) (skipped : List Key) : List PendingRevision :=
  s.revisions.filter fun r =>
    !item_skipped skipped r.item && (s.live.items.any fun l => l.id == r.item)
      && !(deleted_items s skipped).contains r.item

/-- `plan_items`: moves, then revisions, then deletes. -/
def plan_items (s : PublishSnapshot) (skipped : List Key) : ItemsPlan :=
  let moved := moved_items s skipped
  let deleted := deleted_items s skipped
  let revisions := published_revisions s skipped
  { steps :=
      moved.map .MoveItem
        ++ (sortIds (revisions.map (·.item))).filterMap (fun i =>
          (lastWhere (fun r => r.item == i) revisions).map fun r => .PublishRevision i r.revision)
        ++ deleted.map .DeleteItem
    moved
    deleted }

/-- `items_after`: whether item `id` is on Live once the items phase has run. -/
def live_after (s : PublishSnapshot) (items : ItemsPlan) (id : Uuid) : Bool :=
  ((s.live.items.any fun l => l.id == id) || items.moved.contains id)
    && !items.deleted.contains id

/-! ## Dependents phase -/

/-- The items the stage deletes and the plan does not. -/
def kept_items (s : PublishSnapshot) (deleted : List Uuid) : List Uuid :=
  (item_deletions s).filter fun id => !deleted.contains id

/-- The aliases of `rows_of_kept_items`: the Live ones of a kept item. -/
def kept_alias_rows (s : PublishSnapshot) (kept : List Uuid) : List LiveAlias :=
  s.live.aliases.filter fun a => pointsInto kept a.source

/-- The menu links of `rows_of_kept_items`: the Live ones to a kept item, or
through one of its Live aliases. -/
def kept_links (s : PublishSnapshot) (kept : List Uuid) : List Uuid :=
  (s.live.menu_links.filter fun l =>
    pointsInto kept l.path
      || (through_alias l.path && (kept_alias_rows s kept).any fun a =>
        a.alias == l.path && same_site a.tenant l.tenant)).map (·.id)

/-- Whether a path leads through a Live alias whose recorded deletion is
skipped (`links_of_aliases_that_stay`). -/
def through_kept_live_alias (s : PublishSnapshot) (skipped : List Key) (path : String)
    (tenant : Option Uuid) : Bool :=
  through_alias path && s.live.rows.any fun r =>
    r.entity_type == URL_ALIAS && skipped.contains (rowKey URL_ALIAS r.id)
      && r.label == path && same_site r.tenant tenant

/-- Whether a staged alias stays because it, or its item, is skipped. -/
def staged_alias_stays (skipped : List Key) (a : StagedAlias) : Bool :=
  alias_skipped skipped a.alias ||
    match item_of_path a.source with
    | some item => item_skipped skipped item
    | none => false

/-- `links_of_aliases_that_stay`: the menu links through an alias that stays
because it, or its item, is skipped. -/
def links_of_aliases_that_stay (s : PublishSnapshot) (skipped : List Key) : List Uuid :=
  (s.live.menu_links.filter fun l => through_kept_live_alias s skipped l.path l.tenant).map (·.id)
    ++ (s.menu_links.filter fun l =>
      through_kept_live_alias s skipped l.path l.tenant
        || (through_alias l.path && s.aliases.any fun a =>
          staged_alias_stays skipped a && a.alias == l.path && same_site a.tenant l.tenant)).map
      (·.id)

/-- The alias a record of the stage deletes, unless it is skipped. -/
def recorded_alias (skipped : List Key) : Deletion → Option Uuid
  | .UrlAlias id _ => if skipped.contains (rowKey URL_ALIAS id) then none else some id
  | _ => none

/-- The menu link a record of the stage deletes, unless it is skipped. -/
def recorded_link (skipped : List Key) : Deletion → Option Uuid
  | .MenuLink id _ => if skipped.contains (rowKey MENU_LINK id) then none else some id
  | _ => none

/-- The aliases the plan deletes: what the deleted items take and what the
stage deletes, but none of an item that stays. -/
def deleted_aliases (s : PublishSnapshot) (skipped : List Key) (deleted : List Uuid) : List Uuid :=
  sortIds ((((cascade_aliases s skipped deleted).map (·.id))
      ++ s.deletions.filterMap (recorded_alias skipped)).filter fun id =>
    !((kept_alias_rows s (kept_items s deleted)).any fun a => a.id == id))

/-- The menu links the plan deletes, likewise; a link through an alias that
stays is not taken with another item's. -/
def deleted_links (s : PublishSnapshot) (skipped : List Key) (deleted : List Uuid) : List Uuid :=
  sortIds ((((cascade_links s skipped deleted).filter fun id =>
        !(links_of_aliases_that_stay s skipped).contains id)
      ++ s.deletions.filterMap (recorded_link skipped)).filter fun id =>
    !(kept_links s (kept_items s deleted)).contains id)

/-- `Unmoved`: why a staged dependent does not move. -/
inductive Unmoved where
  | Skipped | Held
  deriving Repr, DecidableEq, Inhabited

/-- What happens to a reference to an item: `none` when it moves. -/
def item_fate (s : PublishSnapshot) (skipped : List Key) (items : ItemsPlan) (path : String) :
    Option Unmoved :=
  match item_of_path path with
  | none => none
  | some item =>
    if item_skipped skipped item then some .Skipped
    else if live_after s items item then none
    else some .Held

/-- `alias_fate`. -/
def alias_fate (s : PublishSnapshot) (skipped : List Key) (items : ItemsPlan) (a : StagedAlias) :
    Option Unmoved :=
  if alias_skipped skipped a.alias then some .Skipped else item_fate s skipped items a.source

/-- The staged aliases the plan does not delete. -/
def left_aliases (s : PublishSnapshot) (gone : List Uuid) : List StagedAlias :=
  s.aliases.filter fun a => !gone.contains a.id

/-- `unmoved_aliases`: why the staged aliases of a path do not move, if one
does not; held wins over skipped. -/
def unmoved_alias (s : PublishSnapshot) (skipped : List Key) (items : ItemsPlan) (gone : List Uuid)
    (path : String) : Option Unmoved :=
  let fates := ((left_aliases s gone).filter fun a => a.alias == path).map (alias_fate s skipped items)
  if fates.contains (some .Held) then some .Held
  else if fates.contains (some .Skipped) then some .Skipped
  else none

/-- `menu_link_fate`: its parent left aside. A link to an item depends on that
item, any other on the staged aliases of its path. -/
def menu_link_fate (s : PublishSnapshot) (skipped : List Key) (items : ItemsPlan)
    (gone : List Uuid) (l : StagedMenuLink) : Option Unmoved :=
  if menu_link_skipped skipped l.id then some .Skipped
  else if through_alias l.path then unmoved_alias s skipped items gone l.path
  else item_fate s skipped items l.path

/-- `Above`: what a staged menu link hangs under once the deletes have run. -/
inductive Above where
  | Top | Live | Staged (id : Uuid) | Elsewhere (id : Uuid)
  deriving Repr, DecidableEq, Inhabited

/-- `LinkTree::staged`. -/
def staged_link (s : PublishSnapshot) (id : Uuid) : Option StagedMenuLink :=
  lastWhere (fun l => l.id == id) s.menu_links

/-- `LinkTree::outside`. -/
def outside_link (s : PublishSnapshot) (id : Uuid) : Option ParentLink :=
  lastWhere (fun l => l.id == id) s.parents

/-- The climb of `LinkTree::above`, one link a round, past the deleted ones. -/
def climb (s : PublishSnapshot) (gone : List Uuid) : Nat → Option Uuid → Above
  | 0, _ => .Top
  | _ + 1, none => .Top
  | n + 1, some id =>
    match staged_link s id, outside_link s id with
    | some row, _ => if gone.contains id then climb s gone n row.parent else .Staged id
    | none, some row =>
      if gone.contains id then climb s gone n row.parent
      else if row.live then .Live else .Elsewhere id
    | none, none => .Elsewhere id

/-- `LinkTree::above`: at most one round per link. -/
def above (s : PublishSnapshot) (gone : List Uuid) (l : StagedMenuLink) : Above :=
  climb s gone (s.menu_links.length + s.parents.length + 1) l.parent

/-- Whether a link can move once `moved` have: what it hangs under is on Live. -/
def can_move (s : PublishSnapshot) (gone moved : List Uuid) (id : Uuid) : Bool :=
  match staged_link s id with
  | none => false
  | some l =>
    match above s gone l with
    | .Top | .Live => true
    | .Staged parent => moved.contains parent
    | .Elsewhere _ => false

/-- The rounds of `LinkTree::moves`: each round moves the links that became
ready, until a round finds none. -/
def move_rounds (s : PublishSnapshot) (gone candidates : List Uuid) : Nat → List Uuid → List Uuid
  | 0, moved => moved
  | n + 1, moved =>
    let ready := candidates.filter fun id => !moved.contains id && can_move s gone moved id
    if ready.isEmpty then moved else move_rounds s gone candidates n (moved ++ ready)

/-- The staged menu links the plan does not delete. -/
def left_links (s : PublishSnapshot) (gone : List Uuid) : List StagedMenuLink :=
  s.menu_links.filter fun l => !gone.contains l.id

/-- `LinkTree::moves`: parents before children. Every round but the last moves
a link, so one more round than there are links is enough. -/
def moves (s : PublishSnapshot) (gone : List Uuid) (fate : StagedMenuLink → Option Unmoved) :
    List Uuid :=
  let candidates := sortIds (((left_links s gone).filter fun l => fate l == none).map (·.id))
  move_rounds s gone candidates (candidates.length + 1) []

/-- The climb of `LinkTree::held_under`: whether something above is skipped. -/
def under_skipped (s : PublishSnapshot) (gone : List Uuid) (fate : StagedMenuLink → Option Unmoved) :
    Nat → StagedMenuLink → Bool
  | 0, _ => false
  | n + 1, l =>
    match above s gone l with
    | .Staged up =>
      match staged_link s up with
      | some row =>
        if gone.contains up then false
        else match fate row with
          | some .Skipped => true
          | none => under_skipped s gone fate n row
          | some .Held => false
      | none => false
    | _ => false

/-- `LinkTree::held_under`: the link a link that does not move hangs under,
unless something above it is skipped. -/
def held_under (s : PublishSnapshot) (gone : List Uuid) (fate : StagedMenuLink → Option Unmoved)
    (l : StagedMenuLink) : Option Uuid :=
  match above s gone l with
  | .Staged parent | .Elsewhere parent =>
    if under_skipped s gone fate (s.menu_links.length + 1) l then none else some parent
  | _ => none

/-- `DependentsPlan`. -/
structure DependentsPlan where
  steps : List PublishStep
  held : List ConflictInfo
  deriving Repr, Inhabited

/-- `plan_dependents`: deletes, then moves, then discarded records; and what is
held back. -/
def plan_dependents (s : PublishSnapshot) (skipped : List Key) (items : ItemsPlan) :
    DependentsPlan :=
  let gone_aliases := deleted_aliases s skipped items.deleted
  let gone_links := deleted_links s skipped items.deleted
  let left := left_aliases s gone_aliases
  let fate := menu_link_fate s skipped items gone_aliases
  let moving := moves s gone_links fate
  { steps :=
      gone_aliases.map .DeleteAlias
        ++ gone_links.map .DeleteMenuLink
        ++ (sortIds ((left.filter fun a => alias_fate s skipped items a == none).map (·.id))).map
          .MoveAlias
        ++ moving.map .MoveMenuLink
        ++ s.deletions.filterMap (fun
          | .Other t id => some (.DiscardDeletion t id)
          | _ => none)
    held :=
      (left.filter fun a => alias_fate s skipped items a == some .Held).map
          (fun a => ⟨URL_ALIAS, a.alias, .MissingTarget a.source⟩)
        ++ (left_links s gone_links).filterMap fun l =>
          let target := match fate l with
            | some .Held => some l.path
            | some .Skipped => none
            | none =>
              if moving.contains l.id then none
              else (held_under s gone_links fate l).map fun p => MENU_LINK ++ ":" ++ uuidText p
          target.map fun t => ⟨MENU_LINK, uuidText l.id, .MissingTarget t⟩ }

/-! ## `plan_publish` -/

/-- `plan_publish`: the conflicts, and either a cancel or the ordered writes.
The dependents are planned a second time only when the resolution skips a held
reference. -/
def plan_publish (s : PublishSnapshot) (r : ConflictResolution) : PublishPlan :=
  let detected := detect_conflicts s
  let needed := needed_by_skipped s (skipped_entities detected r)
  let unwritten := fun conflicts => skipped_entities conflicts r ++ needed.map (·.key)
  let first_skipped := unwritten (detected ++ needed)
  let items := plan_items s first_skipped
  let first := plan_dependents s first_skipped items
  let conflicts := detected ++ needed ++ first.held
  if r = .Cancel ∧ conflicts ≠ [] then .Cancelled conflicts
  else
    let skipped := unwritten conflicts
    let dependents :=
      if skipped.all first_skipped.contains then first else plan_dependents s skipped items
    .Writes conflicts (items.steps ++ dependents.steps)

/-! ## Carrying the plan out

The database the steps of `execute_steps` write to: items, aliases and menu
links by id, each on one stage. Everything else a step does (claims, search,
file references, deletion records) refers to none of these. -/

/-- `LIVE_STAGE_ID` (`crates/kernel/src/models/stage.rs`). -/
def LIVE_STAGE_ID : Uuid := 0x0193a5a0000070008000000000000001

/-- A row of `item`: its stage and its current revision. -/
structure ItemRow where
  stage : Uuid
  revision : Option Uuid
  deriving Repr, DecidableEq, Inhabited

/-- A row of `url_alias`. -/
structure AliasRow where
  stage : Uuid
  tenant : Option Uuid
  alias : String
  source : String
  deriving Repr, DecidableEq, Inhabited

/-- A row of `menu_link`. -/
structure LinkRow where
  stage : Uuid
  tenant : Option Uuid
  path : String
  parent : Option Uuid
  deriving Repr, DecidableEq, Inhabited

/-- The rows a publish reads and writes. -/
structure Db where
  item : Uuid → Option ItemRow
  alias : Uuid → Option AliasRow
  link : Uuid → Option LinkRow

/-- `t` with the row of `id` made `row`. -/
def put {α : Type} (t : Uuid → Option α) (id : Uuid) (row : Option α) : Uuid → Option α :=
  fun i => if i = id then row else t i

/-- `UPDATE .. SET stage_id = Live WHERE id = .. AND stage_id = source`. -/
def liveIf (source stage : Uuid) : Uuid := if stage = source then LIVE_STAGE_ID else stage

/-- What a link hangs under once link `id`, which hung under `up`, is deleted:
`MenuLink::delete_in` hands the children of a deleted link to its own parent.
A link that was its own parent leaves them nothing (`ON DELETE SET NULL`). -/
def handedOn (id : Uuid) (up : Option Uuid) (parent : Option Uuid) : Option Uuid :=
  if parent = some id then (if up = some id then none else up) else parent

/-- `execute_batch`, one step: what the step does to the rows. `source` is the
stage being published. -/
def applyStep (source : Uuid) (db : Db) : PublishStep → Db
  | .MoveItem id =>
    { db with item := put db.item id ((db.item id).map fun r =>
        { r with stage := liveIf source r.stage }) }
  | .PublishRevision id revision =>
    { db with item := put db.item id ((db.item id).map fun r => { r with revision := some revision }) }
  | .DeleteItem id => { db with item := put db.item id none }
  | .MoveAlias id =>
    { db with alias := put db.alias id ((db.alias id).map fun r =>
        { r with stage := liveIf source r.stage }) }
  | .DeleteAlias id => { db with alias := put db.alias id none }
  | .MoveMenuLink id =>
    { db with link := put db.link id ((db.link id).map fun r =>
        { r with stage := liveIf source r.stage }) }
  | .DeleteMenuLink id =>
    { db with link := fun i =>
        if i = id then none
        else (db.link i).map fun r =>
          { r with parent := handedOn id ((db.link id).bind (·.parent)) r.parent } }
  | .PublishConfig .. | .PublishCategory _ | .DiscardDeletion .. => db

/-- `apply`: run the steps in order. -/
def apply (source : Uuid) (db : Db) (steps : List PublishStep) : Db :=
  steps.foldl (applyStep source) db

end Trovato.StagePublish
