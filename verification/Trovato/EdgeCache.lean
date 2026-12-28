/-!
# The edge cache headers

A model of the header decision in `crates/kernel/src/middleware/edge_cache.rs`
(B303, B489, B400h), written to be read beside it: the plugin `Cache-Control`
parser (`parse_directive`, `parse_directives`), the merge
(`CacheControl::with`, `CacheControl::tightened`,
`merge_plugin_cache_control`), the renderer (`render_cache_control`), the
`Vary` merge (`merge_vary_cookie`), the decision (`decide`) and the layer's
two halves (`prepare_headers`, `write_decision`), composed as
`cache_layer_headers` composes them.

Header values are modeled as their characters (`List Char`), which is how
every step here reads them: split on commas, trimmed of space and tab, and
compared with ASCII case folding (`Char.toLower`, like Rust's
`to_ascii_lowercase`). The request facts are the booleans the Rust reads
from the request (`request_facts`); how the session cookie is found in the
`Cookie` lines is checked by the differential test, not modeled.

The theorems are in `Trovato/EdgeCacheTheorems.lean`; the oracle
(`trovato_spec --edge-cache`) runs `layer` below.
-/

namespace Trovato.EdgeCache

/-! ## Characters and lists -/

/-- The largest `u64`: a duration past it does not parse. -/
def U64_MAX : Nat := 18446744073709551615

/-- `is_ows`: space or tab. -/
def isOws (c : Char) : Bool := c == ' ' || c == '\t'

/-- `str::trim_matches(is_ows)`. -/
def trim (s : List Char) : List Char :=
  ((s.dropWhile isOws).reverse.dropWhile isOws).reverse

/-- `str::split(',')`: never empty; `[]` splits to `[[]]`. -/
def splitComma : List Char → List (List Char)
  | [] => [[]]
  | c :: cs =>
    if c = ',' then [] :: splitComma cs
    else match splitComma cs with
      | [] => [[c]]
      | w :: ws => (c :: w) :: ws

/-- `str::split_once('=')`: the part before the first `=`, and the rest if
there is one. -/
def splitEq : List Char → List Char × Option (List Char)
  | [] => ([], none)
  | c :: cs =>
    if c = '=' then ([], some cs)
    else ((c :: (splitEq cs).1), (splitEq cs).2)

/-- `to_ascii_lowercase`. -/
def lower (s : List Char) : List Char := s.map Char.toLower

/-- `eq_ignore_ascii_case`. -/
def eqIgnoreCase (a b : List Char) : Bool := lower a == lower b

/-- Join with `", "`. -/
def joinComma : List (List Char) → List Char
  | [] => []
  | [w] => w
  | w :: ws => w ++ ',' :: ' ' :: joinComma ws

/-! ## Durations -/

/-- `u8::is_ascii_digit`. -/
def isDigit (c : Char) : Bool := '0' ≤ c && c ≤ '9'

/-- The value of a run of ASCII digits. -/
def digitsValue (s : List Char) : Nat := s.foldl (fun acc c => acc * 10 + (c.toNat - 48)) 0

/-- `parse_seconds`: a non empty run of ASCII digits whose value fits a `u64`. -/
def parseSeconds (s : List Char) : Option Nat :=
  if s ≠ [] ∧ s.all isDigit = true ∧ digitsValue s ≤ U64_MAX then some (digitsValue s) else none

/-- The ASCII digit for `d < 10`. -/
def digitChar : Nat → Char
  | 0 => '0' | 1 => '1' | 2 => '2' | 3 => '3' | 4 => '4'
  | 5 => '5' | 6 => '6' | 7 => '7' | 8 => '8' | _ => '9'

/-- `format!("{n}")`: decimal, no leading zeros. -/
def natDigits (n : Nat) : List Char :=
  if n < 10 then [digitChar n] else natDigits (n / 10) ++ [digitChar (n % 10)]
termination_by n
decreasing_by omega

/-! ## Directives -/

/-- `Directive`. -/
inductive Directive where
  | Public | Private | NoStore | NoCache
  | MaxAge (n : Nat) | SMaxAge (n : Nat)
  | MustRevalidate | ProxyRevalidate | NoTransform | Immutable
  | StaleWhileRevalidate (n : Nat) | StaleIfError (n : Nat)
  deriving DecidableEq, Repr

/-- The directive names, as their characters. -/
def nPublic : List Char := ['p','u','b','l','i','c']
def nPrivate : List Char := ['p','r','i','v','a','t','e']
def nNoStore : List Char := ['n','o','-','s','t','o','r','e']
def nNoCache : List Char := ['n','o','-','c','a','c','h','e']
def nMaxAge : List Char := ['m','a','x','-','a','g','e']
def nSMaxAge : List Char := ['s','-','m','a','x','a','g','e']
def nMustRevalidate : List Char := ['m','u','s','t','-','r','e','v','a','l','i','d','a','t','e']
def nProxyRevalidate : List Char :=
  ['p','r','o','x','y','-','r','e','v','a','l','i','d','a','t','e']
def nNoTransform : List Char := ['n','o','-','t','r','a','n','s','f','o','r','m']
def nImmutable : List Char := ['i','m','m','u','t','a','b','l','e']
def nStaleWhileRevalidate : List Char :=
  ['s','t','a','l','e','-','w','h','i','l','e','-','r','e','v','a','l','i','d','a','t','e']
def nStaleIfError : List Char := ['s','t','a','l','e','-','i','f','-','e','r','r','o','r']

/-- `parse_directive`: one member, or `none` when it is not on the allowlist
or does not parse. -/
def parseDirective (member : List Char) : Option Directive :=
  let name := lower (splitEq member).1
  match (splitEq member).2 with
  | none =>
    if name = nPublic then some .Public
    else if name = nPrivate then some .Private
    else if name = nNoStore then some .NoStore
    else if name = nNoCache then some .NoCache
    else if name = nMustRevalidate then some .MustRevalidate
    else if name = nProxyRevalidate then some .ProxyRevalidate
    else if name = nNoTransform then some .NoTransform
    else if name = nImmutable then some .Immutable
    else none
  | some v =>
    -- `private="field"` and `no-cache="field"` read as the unqualified
    -- directive, which restricts the whole response: stricter, never looser.
    if name = nPrivate then some .Private
    else if name = nNoCache then some .NoCache
    else if name = nMaxAge then (parseSeconds v).map .MaxAge
    else if name = nSMaxAge then (parseSeconds v).map .SMaxAge
    else if name = nStaleWhileRevalidate then (parseSeconds v).map .StaleWhileRevalidate
    else if name = nStaleIfError then (parseSeconds v).map .StaleIfError
    else none

/-- The trimmed, non empty members of some `Vary` lines, in order: what
`merge_vary_cookie` reads. -/
def members (lines : List (List Char)) : List (List Char) :=
  ((lines.map splitComma).flatten.map trim).filter (· ≠ [])

/-- Put a character at the front of the first member. -/
def consFirst (c : Char) : List (List Char) → List (List Char)
  | [] => [[c]]
  | w :: ws => (c :: w) :: ws

/-- `split_members`: split on the commas outside quoted strings, where a
backslash inside quotes escapes the next character. The flags are the
state: inside quotes, and just after a backslash there. -/
def splitQuoted (quoted escaped : Bool) : List Char → List (List Char)
  | [] => [[]]
  | c :: cs =>
    if quoted then
      if escaped then consFirst c (splitQuoted true false cs)
      else if c = '\\' then consFirst c (splitQuoted true true cs)
      else if c = '"' then consFirst c (splitQuoted false false cs)
      else consFirst c (splitQuoted true false cs)
    else if c = '"' then consFirst c (splitQuoted true false cs)
    else if c = ',' then [] :: splitQuoted false false cs
    else consFirst c (splitQuoted false false cs)

/-- The trimmed, non empty members of some `Cache-Control` lines, in order,
split outside quoted strings: what `parse_directives` reads. -/
def ccMembers (lines : List (List Char)) : List (List Char) :=
  ((lines.map (splitQuoted false false)).flatten.map trim).filter (· ≠ [])

/-- `parse_directives`. -/
def parseDirectives (lines : List (List Char)) : List Directive :=
  (ccMembers lines).filterMap parseDirective

/-- `CacheControl`. (`private` is a Lean keyword, hence `«private»`.) -/
structure CacheControl where
  «public» : Bool := false
  «private» : Bool := false
  no_store : Bool := false
  no_cache : Bool := false
  max_age : Option Nat := none
  s_maxage : Option Nat := none
  must_revalidate : Bool := false
  proxy_revalidate : Bool := false
  no_transform : Bool := false
  immutable : Bool := false
  stale_while_revalidate : Option Nat := none
  stale_if_error : Option Nat := none
  deriving DecidableEq, Repr

/-- `min_seconds`. -/
def minSeconds (a : Option Nat) (b : Nat) : Option Nat :=
  some (match a with | none => b | some a => min a b)

/-- `CacheControl::with`. -/
def CacheControl.with (c : CacheControl) : Directive → CacheControl
  | .Public => { c with «public» := true }
  | .Private => { c with «private» := true }
  | .NoStore => { c with no_store := true }
  | .NoCache => { c with no_cache := true }
  | .MaxAge v => { c with max_age := minSeconds c.max_age v }
  | .SMaxAge v => { c with s_maxage := minSeconds c.s_maxage v }
  | .MustRevalidate => { c with must_revalidate := true }
  | .ProxyRevalidate => { c with proxy_revalidate := true }
  | .NoTransform => { c with no_transform := true }
  | .Immutable => { c with immutable := true }
  | .StaleWhileRevalidate v =>
    { c with stale_while_revalidate := minSeconds c.stale_while_revalidate v }
  | .StaleIfError v => { c with stale_if_error := minSeconds c.stale_if_error v }

/-- `CacheControl::tightened`. -/
def CacheControl.tightened (c : CacheControl) : CacheControl :=
  let c := if c.no_store then { c with «public» := false, s_maxage := none } else c
  if c.«private» then { c with «public» := false } else c

/-- `CacheControl::is_empty`. -/
def CacheControl.isEmpty (c : CacheControl) : Bool := c == {}

/-- `CacheControl::shared_cacheable`. -/
def CacheControl.sharedCacheable (c : CacheControl) : Bool := !c.«private» && !c.no_store

/-- The fold `merge_plugin_cache_control` runs before tightening. -/
def collect (ds : List Directive) : CacheControl := ds.foldl CacheControl.with {}

/-- `merge_plugin_cache_control`. -/
def mergePlugin (lines : List (List Char)) : CacheControl :=
  (collect (parseDirectives lines)).tightened

/-- One directive as it is written. -/
def renderDirective : Directive → List Char
  | .Public => nPublic
  | .Private => nPrivate
  | .NoStore => nNoStore
  | .NoCache => nNoCache
  | .MaxAge v => nMaxAge ++ '=' :: natDigits v
  | .SMaxAge v => nSMaxAge ++ '=' :: natDigits v
  | .MustRevalidate => nMustRevalidate
  | .ProxyRevalidate => nProxyRevalidate
  | .NoTransform => nNoTransform
  | .Immutable => nImmutable
  | .StaleWhileRevalidate v => nStaleWhileRevalidate ++ '=' :: natDigits v
  | .StaleIfError v => nStaleIfError ++ '=' :: natDigits v

/-- The directives of `c`, in the order `render_cache_control` writes them. -/
def toDirectives (c : CacheControl) : List Directive :=
  (if c.«public» then [.Public] else []) ++
  (if c.«private» then [.Private] else []) ++
  (if c.no_store then [.NoStore] else []) ++
  (if c.no_cache then [.NoCache] else []) ++
  (c.max_age.map .MaxAge).toList ++
  (c.s_maxage.map .SMaxAge).toList ++
  (if c.must_revalidate then [.MustRevalidate] else []) ++
  (if c.proxy_revalidate then [.ProxyRevalidate] else []) ++
  (if c.no_transform then [.NoTransform] else []) ++
  (if c.immutable then [.Immutable] else []) ++
  (c.stale_while_revalidate.map .StaleWhileRevalidate).toList ++
  (c.stale_if_error.map .StaleIfError).toList

/-- `render_cache_control`. -/
def render (c : CacheControl) : List Char := joinComma ((toDirectives c).map renderDirective)

/-- The kernel's own `private, no-store`. -/
def privateNoStore : CacheControl := { «private» := true, no_store := true }

/-- The kernel's own `public, max-age=<>, s-maxage=<>`. -/
def kernelPublic (max_age s_maxage : Nat) : CacheControl :=
  { «public» := true, max_age := some max_age, s_maxage := some s_maxage }

/-! ## `Vary` -/

/-- `merge_vary_cookie`'s loop: keep each member not already kept (ignoring
ASCII case), in order. -/
def dedupe (acc : List (List Char)) : List (List Char) → List (List Char)
  | [] => acc
  | p :: ps => dedupe (if acc.any (eqIgnoreCase · p) then acc else acc ++ [p]) ps

/-- `"Cookie"`. -/
def nCookie : List Char := ['C','o','o','k','i','e']

/-- `merge_vary_cookie`: every member of every line once, then `Cookie`
unless one is already there, as one line. -/
def mergeVary (lines : List (List Char)) : List (List Char) :=
  let values := dedupe [] (members lines)
  let values := if values.any (eqIgnoreCase · nCookie) then values else values ++ [nCookie]
  [joinComma values]

/-! ## The layer -/

/-- Everything the layer reads: `LayerFacts`, and the response's
`Cache-Control`, `Vary`, `Content-Type` (as `is_html`) and `Set-Cookie`
(as `sets_cookie`) headers. -/
structure Input where
  max_age : Nat
  s_maxage : Nat
  method_is_get_or_head : Bool
  has_session_cookie : Bool
  has_authorization : Bool
  status_is_200 : Bool
  is_html : Bool
  sets_cookie : Bool
  language_publicly_cacheable : Bool
  /-- The response is a plugin's (`PluginBody`). -/
  plugin_body : Bool
  /-- The `Cache-Control` lines the handler or plugin set, in order. -/
  cache_control : List (List Char)
  /-- `CacheControlIfSetsCookie`. -/
  cache_control_if_sets_cookie : Option (List Char)
  /-- The `Vary` lines the handler or plugin set, in order. -/
  vary : List (List Char)
  deriving Repr

/-- The headers the layer leaves. -/
structure Output where
  cache_control : List (List Char)
  vary : List (List Char)
  deriving DecidableEq, Repr

/-- `Decision`. -/
inductive Decision where
  | LeaveAlone | Public | PrivateNoStore | Nothing
  deriving DecidableEq, Repr

/-- `DecisionInput`, as `prepare_headers` builds it. -/
structure DecisionInput where
  s_maxage : Nat
  method_is_get_or_head : Bool
  status_is_200 : Bool
  is_html : Bool
  has_session_cookie : Bool
  has_authorization : Bool
  sets_cookie : Bool
  language_publicly_cacheable : Bool
  handler_set_cache_control : Bool

/-- `decide`. -/
def decide (d : DecisionInput) : Decision :=
  if d.handler_set_cache_control then .LeaveAlone
  else if d.s_maxage > 0 && d.method_is_get_or_head && !d.has_session_cookie &&
      !d.has_authorization && d.status_is_200 && d.is_html && !d.sets_cookie &&
      d.language_publicly_cacheable then .Public
  else if d.has_session_cookie || d.has_authorization || !d.method_is_get_or_head ||
      d.sets_cookie then .PrivateNoStore
  else .Nothing

/-- `request_may_be_shared`: the request half of the one shareability rule, a
`GET` or `HEAD` carrying neither the session cookie nor `Authorization`. The
page cache's lookup asks this (`Trovato.PageCache`, B400s). -/
def requestMayBeShared (method_is_get_or_head has_session_cookie has_authorization : Bool) :
    Bool :=
  method_is_get_or_head && !has_session_cookie && !has_authorization

/-- `DecisionInput::request_part`. -/
def DecisionInput.requestPart (d : DecisionInput) : Bool :=
  requestMayBeShared d.method_is_get_or_head d.has_session_cookie d.has_authorization

/-- `DecisionInput::response_part`. -/
def DecisionInput.responsePart (d : DecisionInput) : Bool :=
  d.status_is_200 && d.is_html && !d.sets_cookie && d.language_publicly_cacheable

/-- `DecisionInput::could_be_shared`: the one shareability rule, both halves.
`decide` asks it (`decide_public_iff`), and so does the page cache's store. -/
def DecisionInput.couldBeShared (d : DecisionInput) : Bool := d.requestPart && d.responsePart

/-- `DecisionInput::page_cacheable`: shareable, and no handler took the caching
decision itself. -/
def DecisionInput.pageCacheable (d : DecisionInput) : Bool :=
  d.couldBeShared && !d.handler_set_cache_control

/-- `decide` answers `Public` exactly when no handler set `Cache-Control`, the
public half is on, and the one shareability rule passes. -/
theorem decide_public_iff (d : DecisionInput) :
    decide d = .Public ↔
      (d.handler_set_cache_control = false ∧ 0 < d.s_maxage ∧ d.couldBeShared = true) := by
  unfold decide DecisionInput.couldBeShared DecisionInput.requestPart DecisionInput.responsePart
    requestMayBeShared
  cases d.handler_set_cache_control <;>
  cases d.method_is_get_or_head <;> cases d.has_session_cookie <;> cases d.has_authorization <;>
  cases d.status_is_200 <;> cases d.is_html <;> cases d.sets_cookie <;>
  cases d.language_publicly_cacheable <;> by_cases h : 0 < d.s_maxage <;> simp [h]

/-- Whether the request or response is one the kernel keeps private. -/
def privateRequired (i : Input) : Bool :=
  i.has_session_cookie || i.has_authorization || !i.method_is_get_or_head || i.sets_cookie

/-- The `Cache-Control` lines after the `CacheControlIfSetsCookie` swap. -/
def handlerLines (i : Input) : List (List Char) :=
  match i.sets_cookie, i.cache_control_if_sets_cookie with
  | true, some v => [v]
  | _, _ => i.cache_control

/-- `prepare_headers`: the `Cache-Control` and `Vary` lines it leaves. -/
def prepare (i : Input) : List (List Char) × List (List Char) :=
  let lines := handlerLines i
  if i.plugin_body && lines ≠ [] then
    let merged := mergePlugin lines
    if !privateRequired i && !merged.isEmpty then
      ([render merged], if merged.sharedCacheable then mergeVary i.vary else i.vary)
    else ([], i.vary)
  else (lines, i.vary)

/-- The `DecisionInput` `prepare_headers` returns. -/
def decisionInput (i : Input) : DecisionInput :=
  { s_maxage := i.s_maxage
    method_is_get_or_head := i.method_is_get_or_head
    status_is_200 := i.status_is_200
    is_html := i.is_html
    has_session_cookie := i.has_session_cookie
    has_authorization := i.has_authorization
    sets_cookie := i.sets_cookie
    language_publicly_cacheable := i.language_publicly_cacheable
    handler_set_cache_control := (prepare i).1 ≠ [] }

/-- `write_decision`. -/
def write (d : Decision) (i : Input) (cc vary : List (List Char)) : Output :=
  match d with
  | .LeaveAlone | .Nothing => { cache_control := cc, vary := vary }
  | .PrivateNoStore => { cache_control := [render privateNoStore], vary := vary }
  | .Public => { cache_control := [render (kernelPublic i.max_age i.s_maxage)],
                 vary := mergeVary vary }

/-- `cache_layer_headers`: the whole header decision. -/
def layer (i : Input) : Output :=
  write (decide (decisionInput i)) i (prepare i).1 (prepare i).2

/-- The response's `Cache-Control` came from a kernel handler: not a
plugin's, and either set by the handler or swapped in by its
`CacheControlIfSetsCookie`. -/
def fromKernelHandler (i : Input) : Bool :=
  !i.plugin_body && handlerLines i ≠ []

end Trovato.EdgeCache
