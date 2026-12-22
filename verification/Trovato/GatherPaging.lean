import Trovato.Access

/-!
# The Gather paging plan (B400b)

A model of the paging plan of an access checked Gather,
`crates/kernel/src/gather/paging.rs` (B399), for a request that asks for a page
by number alone (a bare `?page=N`, no `page_at` anchor). `GatherService::
fetch_access_filtered` reads candidates in rank order, decides each in Rust,
and `PagePlanner` makes every paging decision: the counting scan, where the page
starts, the windows and their backfill rounds, the scan cap. Each definition
below mirrors the planner step it names.

Anchored requests (a `page_at` link) are not modeled; they are held to
"filter, then paginate" by the Rust property test in `paging.rs`.

Visibility is `Trovato.Access.decide_item_access` applied to each row's
facts, imported and never restated.

The database is modeled by `Db`: the order of the SQL result may differ from
one query to the next, but each answer is a permutation of the rows sorted by
the sort key and then the unique item id, which `query_builder.rs`
`add_sorts` makes every Item gather's order end on. That the answers are
sorted that way, and nothing more, is all the proofs use.

The theorems are in `Trovato/GatherPagingTheorems.lean`.
-/

namespace Trovato.GatherPaging

open Trovato.Access

/-- A candidate row: its item id (unique), its place in the sort order by key
(ties allowed), and the facts the access decision reads. -/
structure Row where
  id : Nat
  key : Int
  facts : AccessFacts
  deriving Inhabited

/-- Whether the viewer may see the row: the access decision on its facts. -/
def Row.visible (r : Row) : Bool := (decide_item_access r.facts).allowed

/-- `ORDER BY key, id`: a row sorts before or equal to another. The `id`
makes the order total over distinct rows, so ties have one order. -/
def before (a b : Row) : Bool := decide (a.key < b.key) || (a.key == b.key && decide (a.id ≤ b.id))

/-- The one order the database returns: rows sorted by `before`. -/
def orderRows (rows : List Row) : List Row := rows.mergeSort before

/-- The database: its rows (ids unique) and what query number `i` returns. Each
answer is the rows in the `ORDER BY key, id` order, whichever query asks. -/
structure Db where
  rows : List Row
  ord : Nat → List Row
  ids_unique : (rows.map (·.id)).Nodup
  perm : ∀ i, (ord i).Perm rows
  sorted : ∀ i, (ord i).Pairwise (fun a b => before a b = true)

/-- `GatherAccessConfig`: the bounds the plan reads. -/
structure Config where
  fetch_factor : Nat
  max_scan : Nat
  max_backfill_rounds : Nat

/-- `Window`: `OFFSET offset LIMIT limit`. -/
structure Window where
  offset : Nat
  limit : Nat

/-- `fetch`: the rows a window names of what query number `call` returns. -/
def fetch (db : Db) (call : Nat) (w : Window) : List Row :=
  ((db.ord call).drop w.offset).take w.limit

/-- `visible_at`: the position of the visible row with `index` visible rows
before it, when the scan saw it. -/
def visibleAt : List Row → Nat → Option Nat
  | [], _ => none
  | r :: t, k =>
    if r.visible then
      (match k with
       | 0 => some 0
       | k + 1 => (visibleAt t k).map (· + 1))
    else (visibleAt t k).map (· + 1)

/-- The planner's loop state (`kept`, `scanned`, `round`, `window`,
`exhausted`). -/
structure State where
  kept : List Row
  scanned : Nat
  round : Nat
  window : Nat
  exhausted : Bool

/-- `page_full`: the page has all its rows. -/
def pageFull (size : Nat) (st : State) : Bool := decide (size ≤ st.kept.length)

/-- `next_window`: the next window of whole rows to fetch, and the state with
its round counted, or `none` when the page is read. `scan` is what the
counting scan read, `start` where the page starts in it. -/
def nextWindow (cfg : Config) (page size : Nat) (scan : List Row) (start : Nat)
    (st : State) : Option (Window × State) :=
  let cursor := start + st.scanned
  let scanEnd := scan.length
  if pageFull size st || decide (scanEnd ≤ cursor) || decide (cfg.max_backfill_rounds ≤ st.round)
      || st.exhausted then
    none
  else
    let limit :=
      if st.round = 0 then
        max st.window (((visibleAt scan (page * size - 1)).map (· + 1)).getD scanEnd - cursor)
      else st.window
    some (⟨cursor, min limit (scanEnd - cursor)⟩, { st with round := st.round + 1 })

/-- `offer`, over one row: keep it when it is visible and the page has room. -/
def offer (size : Nat) (kept : List Row) (r : Row) : List Row :=
  if size ≤ kept.length then kept else if r.visible then kept ++ [r] else kept

/-- The windows loop: while `next_window` names a window, fetch it (as query
number `round`), offer its rows in order, and `end_window`. At most one round
a unit of `fuel`, which `max_backfill_rounds` supplies. -/
def runWindows (db : Db) (cfg : Config) (page size : Nat) (scan : List Row) (start : Nat) :
    Nat → State → State
  | 0, st => st
  | n + 1, st =>
    match nextWindow cfg page size scan start st with
    | none => st
    | some (w, st') =>
      let batch := fetch db st'.round w
      runWindows db cfg page size scan start n
        { kept := batch.foldl (offer size) st'.kept
          scanned := st'.scanned + batch.length
          round := st'.round
          window := st'.window * 2
          exhausted := st'.exhausted || decide (batch.length < w.limit) }

/-- `PlannedPage`, with the numbers of `PageOutcome` the proofs read. -/
structure Planned where
  rows : List Row
  capped : Bool
  total : Nat
  total_is_lower_bound : Bool

/-- `plan_page` for a request with no anchor: page `page` of `size` rows. -/
def plan (db : Db) (cfg : Config) (page size : Nat) : Planned :=
  let scan := fetch db 0 ⟨0, cfg.max_scan⟩
  let scanExhausted := decide (scan.length < cfg.max_scan)
  let start := visibleAt scan ((page - 1) * size)
  let st0 : State :=
    { kept := [], scanned := 0, round := 0, window := size * cfg.fetch_factor, exhausted := false }
  match start with
  | none =>
    { rows := [], capped := !scanExhausted && decide (0 < size),
      total := (scan.filter Row.visible).length, total_is_lower_bound := !scanExhausted }
  | some s =>
    let st := runWindows db cfg page size scan s cfg.max_backfill_rounds st0
    let reachedEnd := decide (scan.length ≤ s + st.scanned)
    { rows := st.kept,
      capped := !pageFull size st && !st.exhausted && !(scanExhausted && reachedEnd),
      total := (scan.filter Row.visible).length, total_is_lower_bound := !scanExhausted }

/-- Filter by the access decision, then paginate: page `page` of the rows
the viewer may see, in order. The definition of a correct page. -/
def filterThenPaginate (rows : List Row) (page size : Nat) : List Row :=
  ((rows.filter Row.visible).drop ((page - 1) * size)).take size


/-! ## Rebuilding the item from the columns `add_access_columns` guarantees

`access_item_from_row` (`gather/access.rs`) rebuilds an `Item` from a
projected row: the columns `ACCESS_COLUMNS` (`id`, `type`, `status`,
`author_id`, `stage_id`), the kind column (`_access_kind`) and the declared
access fields column (`_access_fields`), every other field a default. A row
without a parseable kind is dropped, never defaulted, so a rebuilt item always
carries the row's kind. `ItemService::gather_access_facts` reads an item
through `item.id`, `item.item_type`, `item.author_id`, `item.status`,
`item.kind`, `item.stage_id` and `item.fields`. -/

/-- `Item`, as far as the access check could read it: the seven it reads, and
the others it does not (`title`, the dates, flags, language, group, retention
and comment mode, as one `rest`). -/
structure Item where
  id : String
  item_type : String
  author_id : String
  status : Int
  kind : Int
  stage_id : String
  access_fields : List (String × String)
  rest : List String

/-- `LIVE_STAGE_ID` as a string, the stage that needs no read. -/
def LIVE_STAGE_ID : String := "live"

/-- Everything else `gather_access_facts` reads: the viewer, the stages, the
group facts of an item and each plugin's answer. -/
structure Env where
  viewer : ViewerFacts
  stage : String → StageFacts
  groups : String → String → GroupAccessFacts
  plugins : String → String → List (String × String) → List PluginVerdict

/-- `gather_access_facts`: reads only `id`, `item_type`, `author_id`,
`status`, `kind`, `stage_id` and the access fields of the item. -/
def accessFacts (env : Env) (operation : String) (item : Item) : AccessFacts :=
  { operation, viewer := env.viewer
    item := { id := item.id, item_type := item.item_type, author_id := item.author_id
              published := item.status == 1, kind := item.kind }
    stage := if item.stage_id == LIVE_STAGE_ID then .Found "live" .Public
             else env.stage item.stage_id
    groups := env.groups item.id item.item_type
    plugins := env.plugins item.id item.item_type item.access_fields }

/-- The projected columns of a gather row: the access columns (`id`, `type`,
`status`, `author_id`, `stage_id`), `_access_kind` and `_access_fields`. -/
structure AccessColumns where
  id : String
  item_type : String
  status : Int
  kind : Int
  author_id : String
  stage_id : String
  access_fields : List (String × String)

/-- A projected field of the gather (`QueryField`), as `add_access_columns`
reads it: the name projected, its label and the joined table it is read from
(the base table when `none`). -/
structure Projection where
  field_name : String
  label : Option String
  table_alias : Option String

/-- `ACCESS_COLUMNS` (`gather/access.rs`): the base columns the access pass
reads under their own names. -/
def ACCESS_COLUMNS : List String := ["id", "type", "status", "author_id", "stage_id"]

/-- `add_access_columns`' test for a column a projection already supplies, so
the base column is not added: the projection's name, its label, or its
`fields.` path (`strip_prefix("fields.")`) is the column's name. -/
def Projection.shadows (f : Projection) (col : String) : Bool :=
  f.field_name == col || f.label == some col || f.field_name == "fields." ++ col

/-- The projection is the base column `col` itself. A plain column is selected
under its own name whatever its label (`add_select_fields`), so only the name
and the table count. -/
def Projection.isBase (f : Projection) (col : String) : Bool :=
  f.field_name == col && f.table_alias == none

/-- The row's column `col` is the item's own: every projection that takes the
name is the base column itself, or none takes it and `add_access_columns`
adds the base column. -/
def ownColumn (fields : List Projection) (col : String) : Bool :=
  fields.all fun f => !f.shadows col || f.isBase col

/-- The access columns of a gather row that projects `fields`. Each of
`ACCESS_COLUMNS` (`id`, `type`, `status`, `author_id`, `stage_id`) is the
item's own where `ownColumn` holds; otherwise it is whatever the projection
that took its name holds, as `access_item_from_row` parses it (`stand`). The
kind and the declared access fields are read under reserved names
(`_access_kind`, `_access_fields`) and are always the item's own. -/
def Item.projectedColumns (item : Item) (fields : List Projection) (stand : AccessColumns) :
    AccessColumns :=
  { id := if ownColumn fields "id" then item.id else stand.id
    item_type := if ownColumn fields "type" then item.item_type else stand.item_type
    status := if ownColumn fields "status" then item.status else stand.status
    kind := item.kind
    author_id := if ownColumn fields "author_id" then item.author_id else stand.author_id
    stage_id := if ownColumn fields "stage_id" then item.stage_id else stand.stage_id
    access_fields := item.access_fields }

/-- `access_item_from_row`: an item from the columns, the rest defaulted. -/
def Item.rebuild (c : AccessColumns) : Item :=
  { id := c.id, item_type := c.item_type, author_id := c.author_id, status := c.status
    kind := c.kind
    stage_id := c.stage_id, access_fields := c.access_fields, rest := [] }

end Trovato.GatherPaging
