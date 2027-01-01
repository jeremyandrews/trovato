import Trovato.EdgeCache

/-!
# The anonymous page cache

A model of the shared page cache (B313), written to be read beside
`crates/kernel/src/cache/page.rs` and `crates/kernel/src/middleware/page_cache.rs`:
the request gate and the key (`lookup_key`, `entry_key`), the lookup
(`PageCache::lookup`), the store gate (`storable`, called by
`store_after_render`), the store (`PageCache::store`) and the invalidation
(`cache::page::invalidate`, which the purge drain and
`cache::clear_everywhere` call).

Redis is modeled as its keys: the entries, the version hash `page:v2:tags`
(a field missing from it is version 0) with its epoch field, and the purge
counters, one per site (`page:v2:purges:<site>`) and one for every site
(`page:v2:purges:net`). Since B644 every tag is scoped to its site: a page of
a site is checked against each tag it was built from in the site's form
(`Field.site`), which a purge of that site raises, and as it is
(`Field.net`), which a purge of every site raises; an invalidation is the
drain's batch of purges, each of one site or of every site, and raises the
counter of each site it names and the network's when it names every site. Each Redis call the Rust makes is one atomic step
here, as Redis runs it (a `MULTI` pipeline or one command). A request is
split into the steps other requests may interleave with: its lookup (the
entry and the purge counter, `PageCache::read`, which begins the render
when there is no entry), its check (the versions of a found entry,
`LookupRead::check`: a hit, or the render begun), its evict (the delete of
a stale entry, only if it is still the one the lookup read,
`DELETE_IF_SAME`), its store (the version and purge counter read,
`PageCache::prepare_store`) and its commit (the `SET` of the entry,
`PreparedStore::commit`). A run is any list of these steps, of any number
of requests, in any order. The Rust sends a request's check and evict from
one call (`LookupRead::check`), and its store and commit from one
(`PageCache::store`); the model lets any step of another request run
between them.

Strings the Rust measures in bytes (the host, path and query of the key) are
modeled as their UTF 8 bytes, each a `Nat` below 256. The entry key is the
SHA 256 of `keyPreimage`; the model keys its entries by the preimage itself,
which under SHA 256 collision resistance (`key_separation`) is a renaming of
the Redis key. The Rust appends the server's asset and map versions to the
key; they are the same for every request one server answers, so the model
leaves them out.

Two fields are ghosts, read by no Rust code and kept to state the theorems:
`Entry.stamp`, the step at which the entry's versions were read, and
`State.lastBump`, the step at which each tag was last invalidated. The
pending render also keeps the request it came from, which the Rust keeps in
the request itself.

The theorems are in `Trovato/PageCacheTheorems.lean`; the oracle
(`trovato_spec --page-cache`) runs `run` below.
-/

namespace Trovato.PageCache

open Trovato.EdgeCache (Input DecisionInput decisionInput requestMayBeShared)

/-! ## Limits, from `cache/page.rs` -/

/-- `MAX_BODY_BYTES`. -/
def MAX_BODY_BYTES : Nat := 1024 * 1024
/-- `MAX_PATH_BYTES`. -/
def MAX_PATH_BYTES : Nat := 2048
/-- `MAX_QUERY_BYTES`. -/
def MAX_QUERY_BYTES : Nat := 1024
/-- `MAX_TAGS`. -/
def MAX_TAGS : Nat := 256
/-- `edge_cache::tags::SITE`: the tag every stored page carries. -/
def SITE : String := "site"

/-- A field of the version hash: a tag in its network form, or in the form
of one site (`edge_cache::tags::site_form`). -/
inductive Field where
  /-- The tag as it is: what a purge of every site raises. -/
  | net (t : String)
  /-- The tag of the site `s`: what a purge of that site raises. -/
  | site (s t : String)
  deriving DecidableEq, Repr

/-- The field's name in the hash: the tag, or `<site>/<tag>`. -/
def fieldString : Field → String
  | .net t => t
  | .site s t => s ++ "/" ++ t

/-- `cache::page::entry_fields`: each tag of a page of `site` in its site
form and as it is. -/
def fieldsOf (site : String) (tags : List String) : List Field :=
  tags.flatMap (fun t => [.site site t, .net t])

/-! ## Bytes and the key -/

/-- A byte string: each element a byte, below 256. -/
abbrev Bytes := List Nat

/-- `u8::to_ascii_lowercase`. -/
def lowerByte (b : Nat) : Nat := if 65 ≤ b ∧ b ≤ 90 then b + 32 else b

/-- `str::to_ascii_lowercase`, on the bytes. -/
def lowerBytes (s : Bytes) : Bytes := s.map lowerByte

/-- `u64::to_be_bytes`: eight bytes, most significant first. -/
def be8 (n : Nat) : Bytes :=
  [n / 2^56 % 256, n / 2^48 % 256, n / 2^40 % 256, n / 2^32 % 256,
   n / 2^24 % 256, n / 2^16 % 256, n / 2^8 % 256, n % 256]

/-- One part of the key: its length as eight bytes, then its bytes. -/
def encodePart (p : Bytes) : Bytes := be8 p.length ++ p

/-- Every part, each length prefixed, in order. -/
def encodeParts : List Bytes → Bytes
  | [] => []
  | p :: ps => encodePart p ++ encodeParts ps

/-- `"http"` and `"https"`. -/
def schemeBytes (https : Bool) : Bytes :=
  if https then [104, 116, 116, 112, 115] else [104, 116, 116, 112]

/-- `entry_key` before the hash: `none` when the path or query is too long to
be cached, otherwise what the Rust feeds SHA 256. -/
def keyPreimage (tenant : Bytes) (https : Bool) (host path query : Bytes) : Option Bytes :=
  if path.length > MAX_PATH_BYTES ∨ query.length > MAX_QUERY_BYTES then none
  else some (encodeParts [tenant, schemeBytes https, lowerBytes host, path, query])

/-! ## Requests and responses -/

/-- What the lookup reads of a request. -/
structure Request where
  /-- The method is `GET` or `HEAD`. -/
  get_or_head : Bool
  /-- The method is `HEAD`. -/
  head : Bool
  /-- A `Cookie` line names the session cookie. -/
  has_session_cookie : Bool
  /-- The request carries `Authorization`. -/
  has_authorization : Bool
  /-- `host_of`: the `Host` header, or `none` when there is none. -/
  host : Option Bytes
  /-- The tenant's id, as `Uuid::to_string` writes it. -/
  tenant : Bytes
  /-- The same id as a string: the site its page's fields and purge counter
  are scoped to (`middleware::page_cache::request_site`). -/
  site : String
  /-- The tenant is not the default one and `X-Tenant-Id` chose it. -/
  tenant_from_header : Bool
  /-- The scheme, as `forwarded_https` resolves it. -/
  https : Bool
  /-- The front page address asked for (`RequestedPath`), when `/` was
  rewritten to its target. -/
  requested : Option Bytes
  /-- The URI path. -/
  path : Bytes
  /-- The raw query string, empty when there is none. -/
  query : Bytes
  deriving DecidableEq, Repr

/-- The path in the key: the address asked for, a newline and the path, when
the front page was rewritten; the path otherwise. -/
def keyPath (r : Request) : Bytes :=
  match r.requested with
  | some asked => asked ++ 10 :: r.path
  | none => r.path

/-- `lookup_key`: the request half of the shareability rule, a non empty host,
a tenant not chosen by a header, and the path and query within their limits. -/
def lookupKey (r : Request) : Option Bytes :=
  if requestMayBeShared r.get_or_head r.has_session_cookie r.has_authorization = false then none
  else match r.host with
    | none => none
    | some [] => none
    | some host =>
      if r.tenant_from_header then none
      else keyPreimage r.tenant r.https host (keyPath r) r.query

/-- What the store reads of a finished response, past the session layer. -/
structure Response where
  status : Nat
  /-- `Content-Type`, when it is there and readable. -/
  content_type : Option String
  /-- `Content-Language`. -/
  content_language : Option String
  /-- The response sets a cookie. -/
  sets_cookie : Bool
  /-- The language is the same for every visitor of the URL (`layer_facts`). -/
  language_publicly_cacheable : Bool
  /-- `PluginBody`. -/
  plugin_body : Bool
  /-- The `Cache-Control` lines the handler or plugin set. -/
  cache_control : List (List Char)
  /-- `CacheControlIfSetsCookie`. -/
  cache_control_if_sets_cookie : Option (List Char)
  /-- The `Vary` lines the handler or plugin set. -/
  vary : List (List Char)
  /-- `SandboxedDocument`: a plugin's raw document. -/
  sandboxed : Bool
  /-- The body's size is known up front (`size_hint().exact()`). -/
  size_known : Bool
  /-- The body. -/
  body : String
  /-- The body is valid UTF 8 (when not, `body` is unused). -/
  body_utf8 : Bool
  /-- The tags the render recorded. -/
  tags : List String
  /-- `MapPolicy`: the page has a map. -/
  map : Bool
  deriving Repr

/-- What is fixed for a server: the edge cache settings and how a
`Content-Type` value is read as HTML (`is_html_content_type`). -/
structure Config where
  max_age : Nat
  s_maxage : Nat
  isHtml : String → Bool

/-- The edge cache layer's facts for a response to a request
(`layer_facts`, then the response's own headers). -/
def edgeInput (cfg : Config) (r : Request) (resp : Response) : Input :=
  { max_age := cfg.max_age
    s_maxage := cfg.s_maxage
    method_is_get_or_head := r.get_or_head
    has_session_cookie := r.has_session_cookie
    has_authorization := r.has_authorization
    status_is_200 := resp.status == 200
    is_html := (resp.content_type.map cfg.isHtml).getD false
    sets_cookie := resp.sets_cookie
    language_publicly_cacheable := resp.language_publicly_cacheable
    plugin_body := resp.plugin_body
    cache_control := resp.cache_control
    cache_control_if_sets_cookie := resp.cache_control_if_sets_cookie
    vary := resp.vary }

/-! ## Entries and the state -/

/-- `Entry`, and the ghost `stamp`. -/
structure Entry where
  status : Nat
  content_type : String
  content_language : Option String
  body : String
  /-- The fields checked (the Rust `Entry.fields`). -/
  tags : List Field
  /-- The tags the render recorded, replayed on a hit (the Rust `Entry.tags`). -/
  recorded : List String
  /-- The site the page is of. -/
  site : String
  versions : List Nat
  epoch : String
  map : Bool
  /-- Ghost: the step at which `versions` were read. -/
  stamp : Nat
  deriving DecidableEq, Repr

/-- `PendingStore`: a render begun by a miss. -/
structure Pending where
  key : Bytes
  /-- The purge counters read with the lookup: the site's and the network's. -/
  purges : Nat × Nat
  head : Bool
  /-- Ghost: the request. -/
  req : Request

/-- `LookupRead`: an entry a lookup found, whose versions are read next. -/
structure Reading where
  key : Bytes
  entry : Entry
  /-- The purge counters read with the entry: the site's and the network's. -/
  purges : Nat × Nat
  /-- Ghost: the request. -/
  req : Request

/-- The page cache's part of Redis, the requests in flight, and the ghosts. -/
structure State where
  /-- The entries, by key. -/
  entries : Bytes → Option Entry
  /-- `page:v2:tags`: each field's version (missing is 0). -/
  versions : Field → Nat
  /-- The epoch field of `page:v2:tags`. -/
  epoch : Option String
  /-- The purge counters: `some s` is `page:v2:purges:<s>`, `none` is
  `page:v2:purges:net`. -/
  purges : Option String → Nat
  /-- The entry each request's lookup found and has not yet checked. -/
  reading : Nat → Option Reading
  /-- The stale entry each request's check found and has not yet deleted. -/
  stale : Nat → Option (Bytes × Entry)
  /-- The render each request has in flight. -/
  pending : Nat → Option Pending
  /-- An entry a request has decided to store and not yet `SET`. -/
  writing : Nat → Option (Bytes × Entry)
  /-- Ghost: the number of the next step. -/
  clock : Nat
  /-- Ghost: the step that last invalidated each field (0: none did). -/
  lastBump : Field → Nat

/-- An empty Redis. -/
def init : State :=
  { entries := fun _ => none, versions := fun _ => 0, epoch := none, purges := fun _ => 0,
    reading := fun _ => none, stale := fun _ => none, pending := fun _ => none,
    writing := fun _ => none, clock := 1, lastBump := fun _ => 0 }

/-- Replace one value of a function. -/
def upd {α β : Type} [DecidableEq α] (f : α → β) (a : α) (b : β) : α → β :=
  fun x => if x = a then b else f x

/-! ## The steps -/

/-- One step of a run. -/
inductive Event where
  /-- A request reaches `page_cache_lookup`, which reads the entry and the
  purge counter (`PageCache::read`); with no entry its render begins. -/
  | lookup (rid : Nat) (r : Request)
  /-- The request's found entry has its versions read (`LookupRead::check`):
  a hit, or its render begins. -/
  | check (rid : Nat)
  /-- The stale entry the check found is deleted if it is still there
  (`DELETE_IF_SAME`). -/
  | evict (rid : Nat)
  /-- The request's finished response reaches `store_after_render`; `epoch`
  is the value `HSETNX` writes if the hash has none. -/
  | store (rid : Nat) (resp : Response) (epoch : String)
  /-- The store's `SET`. -/
  | commit (rid : Nat)
  /-- `cache::page::invalidate`: the drain's batch, as `edge_cache::Pending`
  builds it (each element the tags of one site's purge, `some s`, or of a
  purge of every site, `none`), or everything (`all`), which one half of
  `clear_everywhere` is. -/
  | invalidate (batch : List (Option String × List String)) (all : Bool)
  /-- An entry's time to live ends. -/
  | expire (key : Bytes)

/-- What a step answers. -/
inductive Output where
  /-- The page cache took no part. -/
  | bypass
  /-- An entry was found; its versions are read next. -/
  | found
  /-- A current entry, served. -/
  | hit (e : Entry)
  /-- No usable entry: the request renders. -/
  | miss
  /-- What the store did. -/
  | stored (b : Bool)
  /-- A step with no answer. -/
  | done
  deriving DecidableEq, Repr

/-- `PageCache::lookup`'s test: every stored version is the current one,
under the current epoch. -/
def fresh (s : State) (e : Entry) : Bool :=
  e.tags ≠ [] && e.tags.length == e.versions.length && e.epoch ≠ "" &&
    s.epoch == some e.epoch && (e.tags.zip e.versions).all (fun tv => s.versions tv.1 == tv.2)

/-- The entry as Redis holds it: everything but the ghost. -/
def Entry.stored (e : Entry) : Entry := { e with stamp := 0 }

/-- The purge counters a page of `site` depends on, as the lookup and the
store read them: the site's and the network's. -/
def countersOf (s : State) (site : String) : Nat × Nat := (s.purges (some site), s.purges none)

/-- Begin a render: the pending key and the purge counters read with the
lookup. -/
def beginRender (s : State) (rid : Nat) (k : Bytes) (r : Request) (purges : Nat × Nat) : State :=
  { s with pending := upd s.pending rid (some { key := k, purges := purges, head := r.head, req := r }) }

/-- The tags a stored page carries: those the render recorded, and `site`. -/
def pageTags (tags : List String) : List String :=
  if SITE ∈ tags then tags else SITE :: tags

/-- `storable`, the gate of `store_after_render`: the content type and the
tags to store, or `none`. -/
def storeGate (cfg : Config) (p : Pending) (resp : Response) : Option (String × List String) :=
  let i := edgeInput cfg p.req resp
  if p.head then none
  else if (decisionInput i).pageCacheable = false then none
  else if resp.sandboxed then none
  else if (EdgeCache.prepare i).2 ≠ [] then none
  else match resp.content_type with
    | none => none
    | some ct =>
      if resp.size_known = false ∨ resp.body.utf8ByteSize > MAX_BODY_BYTES then none
      else if resp.body_utf8 = false then none
      else some (ct, pageTags resp.tags)

/-- The fields `invalidate` adds one to: `site` as it is for everything, each
tag in the form of its purge's scope otherwise. -/
def bumpedFields (batch : List (Option String × List String)) (all : Bool) : List Field :=
  if all then [.net SITE]
  else batch.flatMap (fun b => match b.1 with
    | some s => b.2.map (Field.site s)
    | none => b.2.map Field.net)

/-- Whether `invalidate` raises the counter `c`: the network's for
everything; otherwise a site's when a purge of that site names a tag, and the
network's when a purge of every site does. -/
def raises (batch : List (Option String × List String)) (all : Bool) (c : Option String) : Bool :=
  if all then c == none else batch.any (fun b => b.1 == c && !b.2.isEmpty)

/-- One `INCR` of each counter the batch raises. -/
def bumpCounters (s : State) (batch : List (Option String × List String)) (all : Bool) : State :=
  { s with purges := fun c => if raises batch all c then s.purges c + 1 else s.purges c }

/-- One `HINCRBY`. -/
def bumpOne (s : State) (t : Field) : State :=
  { s with versions := upd s.versions t (s.versions t + 1), lastBump := upd s.lastBump t s.clock }

/-- The next step's number. -/
def tick (s : State) : State := { s with clock := s.clock + 1 }

/-- One step. -/
def step (cfg : Config) (s : State) : Event → State × Output
  | .lookup rid r =>
    match lookupKey r with
    | none => (tick s, .bypass)
    | some k =>
      match s.entries k with
      | none => (tick (beginRender s rid k r (countersOf s r.site)), .miss)
      | some e =>
        -- An entry that cannot be checked is a miss before the version read.
        if e.tags = [] ∨ e.tags.length ≠ e.versions.length then
          (tick (beginRender s rid k r (countersOf s r.site)), .miss)
        else
          let rd : Reading := { key := k, entry := e, purges := countersOf s r.site, req := r }
          (tick { s with reading := upd s.reading rid (some rd) }, .found)
  | .check rid =>
    match s.reading rid with
    | none => (tick s, .done)
    | some rd =>
      let s := { s with reading := upd s.reading rid none }
      if fresh s rd.entry then (tick s, .hit rd.entry)
      else
        (tick (beginRender { s with stale := upd s.stale rid (some (rd.key, rd.entry)) }
          rid rd.key rd.req rd.purges), .miss)
  | .evict rid =>
    match s.stale rid with
    | none => (tick s, .done)
    | some (k, e) =>
      let s := { s with stale := upd s.stale rid none }
      match s.entries k with
      | some e' =>
        if e'.stored = e.stored then (tick { s with entries := upd s.entries k none }, .done)
        else (tick s, .done)
      | none => (tick s, .done)
  | .store rid resp ep =>
    match s.pending rid with
    | none => (tick s, .stored false)
    | some p =>
      let s := { s with pending := upd s.pending rid none }
      match storeGate cfg p resp with
      | none => (tick s, .stored false)
      | some (ct, tags) =>
        if resp.body.utf8ByteSize > MAX_BODY_BYTES ∨ tags = [] ∨ tags.length > MAX_TAGS then
          (tick s, .stored false)
        else
          let epoch := s.epoch.getD ep
          let s := { s with epoch := some epoch }
          if countersOf s p.req.site ≠ p.purges then (tick s, .stored false)
          else
            let fields := fieldsOf p.req.site tags
            let e : Entry :=
              { status := resp.status, content_type := ct,
                content_language := resp.content_language, body := resp.body, tags := fields,
                recorded := tags, site := p.req.site,
                versions := fields.map s.versions, epoch := epoch, map := resp.map,
                stamp := s.clock }
            (tick { s with writing := upd s.writing rid (some (p.key, e)) }, .stored true)
  | .commit rid =>
    match s.writing rid with
    | none => (tick s, .done)
    | some (k, e) =>
      (tick { s with entries := upd s.entries k (some e), writing := upd s.writing rid none }, .done)
  | .invalidate batch all =>
    (tick (bumpCounters ((bumpedFields batch all).foldl bumpOne s) batch all), .done)
  | .expire k => (tick { s with entries := upd s.entries k none }, .done)

/-- The state after a run. -/
def exec (cfg : Config) (s : State) : List Event → State
  | [] => s
  | ev :: evs => exec cfg (step cfg s ev).1 evs

/-- Every answer of a run, in order. -/
def outputs (cfg : Config) (s : State) : List Event → List Output
  | [] => []
  | ev :: evs => (step cfg s ev).2 :: outputs cfg (step cfg s ev).1 evs

/-- `clear_everywhere`: everything invalidated, the generations bumped and
settled (`between`, any steps of other requests), and everything again. -/
def clearEverywhere (between : List Event) : List Event :=
  [.invalidate [] true] ++ between ++ [.invalidate [] true]

/-- The response a hit builds, as the edge cache layer reads it: the stored
status and content type, no cookie, no `Cache-Control` or `Vary`, and a
language the stored page already passed (`PageCacheHit`). -/
def hitInput (cfg : Config) (r : Request) (e : Entry) : Input :=
  { max_age := cfg.max_age
    s_maxage := cfg.s_maxage
    method_is_get_or_head := r.get_or_head
    has_session_cookie := r.has_session_cookie
    has_authorization := r.has_authorization
    status_is_200 := e.status == 200
    is_html := cfg.isHtml e.content_type
    sets_cookie := false
    language_publicly_cacheable := true
    plugin_body := false
    cache_control := []
    cache_control_if_sets_cookie := none
    vary := [] }

/-- The tags the edge cache's tag header names: those recorded, and `site`
(`tags_header_value`). -/
def headerTags (recorded : List String) (t : String) : Prop := t = SITE ∨ t ∈ recorded

/-- What a response serves: its status, content type and language, its body
(none for a `HEAD`), and the tags it records for the edge cache's tag
header. -/
structure Served where
  status : Nat
  content_type : Option String
  content_language : Option String
  body : String
  recorded : List String
  deriving DecidableEq, Repr

/-- What a hit serves (`hit_response`): the stored status, content type,
language and body, none for a `HEAD`, and the stored tags it records. -/
def hitServed (head : Bool) (e : Entry) : Served :=
  { status := e.status, content_type := some e.content_type,
    content_language := e.content_language, body := if head then "" else e.body,
    recorded := e.recorded }

/-- What a miss serves of the response it rendered. -/
def missServed (head : Bool) (resp : Response) : Served :=
  { status := resp.status, content_type := resp.content_type,
    content_language := resp.content_language, body := if head then "" else resp.body,
    recorded := resp.tags }

/-! ## For the oracle -/

/-- `str::trim` on the characters a header value may hold. -/
def trimWs (s : List Char) : List Char :=
  let ws (c : Char) : Bool := c == ' ' || c == '\t'
  ((s.dropWhile ws).reverse.dropWhile ws).reverse

/-- `is_html_content_type`: the part before the first `;`, trimmed, is
`text/html` ignoring ASCII case. -/
def isHtmlContentType (ct : String) : Bool :=
  let mime := ct.toList.takeWhile (· ≠ ';')
  EdgeCache.eqIgnoreCase (trimWs mime) ['t','e','x','t','/','h','t','m','l']

end Trovato.PageCache
