# Verification

Two kinds of model of Trovato live here:

- `tla/`: TLA+ specifications of cache generations and the edge cache purge
  drain, model checked by `scripts/tla-check.sh` (B405).
- The rest of this directory: Lean 4 models of the item access rule (B400a),
  of the edge cache headers (B400h), of the anonymous page cache (B400s), of
  Gather paging and the field filter (B400b), of the permission model and token
  scopes (B400c) and of stage publishing (B400f), with proofs of what they
  guarantee. This README is about those; the edge cache model, the page cache
  model, the Gather model, the permission model and the publish model each have
  their own section,
  [The edge cache headers](#the-edge-cache-headers-b400h),
  [The anonymous page cache](#the-anonymous-page-cache-b400s),
  [Gather paging and the field filter](#gather-paging-and-the-field-filter-b400b),
  [The permission model and token scopes](#the-permission-model-and-token-scopes-b400c) and
  [Publishing a stage](#publishing-a-stage-b400f).

## What is modeled

`decide_item_access` in `crates/kernel/src/access/decide.rs` decides whether a
viewer may view, update or delete an item. It is a pure function of
`AccessFacts`, a sequence of steps where the first that decides is the
answer: the administrator bypass, the item's kind (BG11 part 6: an item of any
kind but content is decided by its kind's rule alone: a media item by the
media rule of BG15 part 4, a comment by the comment rule of BG11 part 8, a menu
link by the menu link rule of BG15 part 18, a translation by the translation rule
of BG167, a profile by the profile rule of BG11 part 14, every other kind denied until its rule lands), the stage, group rules, the published fast path, the plugins'
`tap_item_access` answers, and the site role permissions. An item's kind is its
code (`item.kind`), an `Int` in the model; content is 0.

`Trovato/Access.lean` mirrors it. Every structure has the Rust type's name and
fields, and every definition the Rust function's name, so the two can be read
side by side. A `Uuid` is modeled as its string: the rule only compares two for
equality. Lean core only: no Mathlib, no Batteries.

How the facts are gathered (the database queries behind them) and the SQL
predicates that pre select visible items are not modeled here; the SQL is held
to the rule by `crates/kernel/tests/access_agreement_test.rs`.

## What is proven

`Trovato/AccessTheorems.lean`, each theorem about the model's
`decide_item_access`:

1. **Default deny** (`default_deny`). When no step's grant condition holds (no
   bypass, no group allow, no fast path, no plugin grant that reaches the item
   and counts, no role permission), the answer is deny. A plain plugin `Grant`
   reaches only a published item; `GrantUnpublished` reaches any (B411).
2. **Internal stages** (`anonymous_never_on_internal_stage`). The anonymous
   visitor is denied every operation on an item on an Internal stage: by the
   stage step on content, by the media rule's, the comment rule's or the menu
   link rule's own stage step on an item of theirs, by the Kind step on any
   other kind.
3. **Unpublished items** (`unpublished_view`). Viewing an unpublished item is
   never decided by the published fast path, and is allowed exactly when one
   of six steps decides it with its condition holding: the bypass (the
   administrator); a group allow (a governing group
   grants the view, and the viewer is not anonymous on an Internal stage); a
   plugin grant (some plugin answers `GrantUnpublished`, none denies, and no
   group governs the item; a plain `Grant` does not open an unpublished item); `view any content`, `view any {type}` or `view {type} content`; the
   signed in author (a signed in person, never the background principal)
   holding `view own content` or `view own {type}`; or that author holding
   `view own unpublished content`. Proven both ways.
   The converse is also stated from the facts alone
   (`unpublished_view_allowed_when`): when the facts open one of the six ways in
   and no earlier step closes it (the Kind step included: the item is content,
   or the viewer the administrator), the view is allowed. Its corollary
   (`anonymous_never_sees_unpublished`): an anonymous visitor with no plugin
   `GrantUnpublished`, no group allow and none of those role permissions never sees an
   unpublished item.
4. **A plugin's Deny** (`plugin_deny_wins`). A plugin's Deny beats every role
   grant. The only answers other than that Deny are the ones an earlier step
   gives: the bypass, the Kind step, the stage step, group rules on a governed item (unreadable
   group facts included), and the published fast path. On an item none of those
   decide, the answer is the plugin's Deny.
5. **Private groups** (`private_groups`). One principle runs through group
   rules: an exemption from them drops a group's Deny but never its Allow, and
   a private group an item is listed in hides it from its outsiders unless
   another group it is in allows them, whether or not the item is itself a
   group (B480). For a view of an item listed in
   at least one group whose type governs `view`, by a viewer who is not the
   administrator and does not hold `bypass
   group access`: the answer is an allow only when group rules allow it
   through a governing group the item is in, where the viewer is an active
   member or whose type is not private, or when the item is itself a group
   the viewer is an active member of (whose enclosing groups' Deny does not
   reach them). The theorem also states its limits: for an item that is not
   a group, a group whose type does not govern `view` hides nothing; the
   administrator skips group rules (the answer is
   what it would be with no groups at all); and `bypass group access` gives
   the answer without groups unless a group allows. Its corollary
   (`private_group_content_hidden`): when every governing group holding an
   item is private, an outsider, a pending member and an invited member of
   each never see it, unless the item is a group they are an active member
   of. `private_group_hides_a_group_item` gives a club in a private team,
   hidden from the team's outsiders though the club's own type governs
   nothing, and `bypass_sees_through_a_private_group` shows that the same
   club is shown to an outsider who holds `bypass group access`: the
   permission drops the team's Deny. `bypass_never_denies`: whatever the
   facts, holding `bypass group access` never gives `GroupDeny`. (The kernel
   refuses to save a group type that lists another group type as content, so
   a group listed in a group arises only from a write past that check; the
   rule hides it all the same.)
6. **More grants never take access away** (`more_grants_never_deny`). A viewer
   with more site permissions (`bypass group access` among them), more site
   roles or more individual group roles is allowed whatever they were allowed
   before, with no exception. A membership raised to active is not one of
   these grants: an active member holds the insider roles and not the
   outsider ones (beyond the anonymous floor of theorem 7), and a type
   configures the two independently, so `active_membership_can_deny` gives a
   page an outsider sees, through a role mapped from `authenticated`,
   and an active member does not.
7. **Nobody sees less than the anonymous visitor** (B485a). In a type that is
   not private, what its outsider roles mapped from `anonymous` grant is
   a floor every viewer holds (`anonymous_floor_has`). `role_floor`: whatever
   group permission a viewer who is not signed in holds in a type as a non
   member, every viewer holds there whatever their standing. (A viewer who is
   not signed in holds the site role `anonymous` and no other, whatever
   roles their facts list: `holds_site_role`.) `group_floor`: where group rules
   allow the anonymous visitor, a member of nothing, an operation on an item,
   they never deny it to the viewer of the same facts, signed in or not and
   whatever their standing in each group (not a member, pending, invited or
   active). A private type has no floor, so `private_groups` and its
   corollaries hold unchanged.

8. **The Kind step** (`non_content_denied`, BG11 part 6). Every item of a kind
   but content, media, comment, menu link, translation and profile is denied, at the Kind step, to every viewer but the
   administrator: whatever they hold, no role grant for content (`view any
   content`, `edit any content`, `{op} any {type}`), no plugin, no group and no
   stage reaches it, and the background principal is no exception. So a form
   submission is never visible to a viewer without a grant on its form, the
   administrator aside (no kind but media, comment, menu link, translation and profile has a grant yet). Its corollary
   (`allowed_only_admin_or_content`): whatever is allowed is the
   administrator's, a content item's, a media item's, a comment's, a menu
   link's, a translation's or a profile's; and on a content item
   the Kind step decides nothing (`content_passes_the_kind_step`), so theorems
   1 to 7 are about content as they were. Where one of them speaks of every
   kind, it states the media rule's, the comment rule's, the menu link rule's,
   the translation rule's and the profile rule's cases too: default
   deny lists their grants, the Internal stage theorem holds
   for an item of theirs by their rules' own stage steps,
   `unpublished_view` adds the four rules as a seventh to a tenth way in, and `private_groups` is about items none of them decides
   (a comment in a private group is hidden with the item it is on, theorem 10).
9. **The media rule** (BG15 part 4). A media item is decided by the media rule
   alone (`media_decided_by_its_rule`); it is visible only to the
   administrator, a holder of `administer media`, `edit any media` or `access
   media overview`, its signed in author, or a viewer who may view an item
   using it (`media_visible_only_if`); and no content grant, plugin answer or
   group standing reaches it (`no_content_grant_reaches_media`). More grants
   never take a media item away either (`more_grants_never_deny`).
10. **The comment rule** (BG11 part 8). A comment is decided by the comment rule
    alone (`comment_decided_by_its_rule`). It is visible only to the
    administrator, or to a viewer who may view the item it is on
    (`host_viewable`) when it is published, or they are its signed in author, or
    they hold `administer comments` (`comment_visible_only_if`), and on a stage
    the viewer may read those facts are enough (`comment_visible_when`). So a
    comment is hidden with its item, from its author and from a holder of
    `administer comments` too (`comment_hidden_with_its_host`), and an
    unpublished one from everybody else (`unpublished_comment_hidden`). No
    content grant or group standing changes the answer
    (`no_content_grant_reaches_a_comment`): of what the viewer holds it reads the
    six comment permissions alone, and without one of them, a plugin's Grant or
    authorship only the view of a published comment is open
    (`comment_denied_without_a_comment_grant`). A plugin's Deny denies every
    operation but the view (`comment_plugin_deny_wins`), and a view asks no
    plugin (`comment_view_ignores_plugins`). More grants never take a comment
    away either (`more_grants_never_deny`). Whether the viewer may view the item
    is a fact the kernel gathers, not a thing the model proves.
11. **The menu link rule** (BG15 part 18). A menu link is decided by the menu
    link rule alone (`link_decided_by_its_rule`). It is visible only to the
    administrator, a holder of the permission the link names
    (`menu_permission`, the one that changes the menus of its site), or a viewer
    who may follow it (`target_viewable`) when it is enabled and on Live
    (`link_visible_only_if`), and on Live those facts are
    enough (`link_visible_when`). Only the holder of that permission and the
    administrator change it (`link_changed_only_by_menu_editors`), and a link of
    another site, which names no permission, is closed to everybody but the
    administrator (`link_of_another_site_is_closed`). No content grant, plugin
    answer, group standing or authorship reaches it
    (`no_content_grant_reaches_a_link`). Which permission that is, and whether
    the viewer may follow the link, are facts the kernel gathers.
12. **The translation rule** (BG167). A translation holds the words of another
    item, its original, in one language, and is decided by the translation rule
    alone (`translation_decided_by_its_rule`), from what the viewer may do with
    the original (`OriginalFacts`). It is visible only to the administrator, to a
    viewer who may view the original when it is published, or to one who may
    translate the original (`translation_visible_only_if`): one who may edit it,
    or, when it is content they may view, who holds `translate content`. So it is
    hidden with its original (`translation_hidden_with_its_original`), and on a
    stage the viewer may read a published one is shown with it
    (`translation_visible_when`). Only who may translate the original writes it,
    and only who may delete the original deletes it
    (`translation_changed_only_by`); `translate content` alone writes no
    translation of an item that is not content
    (`translate_content_reaches_content_alone`). No other grant, group standing,
    plugin answer or authorship reaches it
    (`no_other_grant_reaches_a_translation`). What the viewer may do with the
    original are facts the kernel gathers, by the same check on the original.
13. **The tile rule** (BG15 part 13). Outside rendering, a tile item is decided
    by the tile rule alone (`tile_decided_by_its_rule`). It is visible only to
    the administrator or a holder of the permission the facts name
    (`tile_permission`, the one that opens its site's tile screens where the
    request is: `administer site tiles` on a hosted site's own host,
    `administer site` elsewhere), and that permission is always one of those
    two (`tile_visible_only_with_the_permission_here`, and `tile_visible_only_if`
    whatever the host). A tile of another site names none and is closed to
    everybody but the administrator. Which permission that is, is a fact the
    kernel gathers.

14. **The profile rule** (BG11 part 14). A profile is decided by the profile rule
    alone (`profile_decided_by_its_rule`). It is visible only to the person it is
    of, to holders of `administer users` and, while its account is active, to
    holders of `access user profiles` (`profile_visible_only_if`), so a blocked
    account's profile is hidden from everybody else (`blocked_profile_hidden`).
    It is changed only by its person or by `administer users`, and created by
    nobody (`profile_changed_only_by`); no other grant, group standing or plugin
    answer reaches it (`no_other_grant_reaches_a_profile`). Whether the account is
    active is a fact the kernel gathers.

Determinism and totality need no theorem: the model is a total Lean function
with nothing partial in it.

The other theorems in the file are lemmas: what each step can answer, and the
monotonicity of each step.

`scripts/check_axioms.lean` prints the axioms every theorem depends on and fails
if any is `sorryAx` or anything but `propext`, `Classical.choice` and
`Quot.sound` (`native_decide` would show up as an extra axiom). It finds the
theorems by module, so a new one is checked without being listed.

## How the model is held to the Rust

The proofs are about the Lean definition. The model is a second
implementation, and nothing proves it equal to the Rust; it is held to the
Rust by testing, which shows agreement on the cases tried, not on every input:

- `trovato_spec` (`Main.lean`) reads one JSON `AccessFacts` per line on standard
  input and writes one JSON `AccessDecision` per line, in serde's shape, by
  running the same `decide_item_access` the theorems are about.
- `crates/kernel/tests/access_lean_differential_test.rs` generates facts with
  `proptest` (biased so private groups, Internal stages, a plugin Deny and
  unpublished items each appear in at least a quarter of cases, the anonymous
  floor is reached in at least a fifth and decides a scope check the decision
  reads in about one case in sixteen, and every step decides some), streams them to `trovato_spec`, and compares each answer with
  the Rust function's. It also replays `crates/kernel/tests/fixtures/access_cases.json`.
- Generated facts draw on small fixed pools (operations, item types,
  permissions, three user ids, at most three groups and three plugins), chosen
  so that names coincide and every step decides. A disagreement outside those
  pools would not be seen.
- `schema.txt` is what `trovato_spec --schema` prints: every structure's fields
  and every enum's variants, read from the Lean definitions. The unit test
  `access::lean_schema_test` builds the same list from serde, so adding a field
  to `AccessFacts` or a variant to `AccessStep` fails `cargo test` until the
  model follows. The differential test checks the file against the oracle.

## What the JSON checks establish

`facts_roundtrip` proves that decoding an encoded Lean request returns every original
field, provided the three UUIDs already have their canonical spelling.
`canonicalUuid_idem` proves that normalizing an accepted UUID a second time preserves it.
`decision_roundtrip` covers every decision. Each enum has a constructor round trip
and a proof that its renamed constructor names are distinct.

The echo property feeds serde output through the Lean decoder and encoder and compares
the resulting JSON values on every generated case. This tests round trip consistency
with serde. The direct decode test checks field correspondence by inspecting Lean
projections before encoding. Its thirteen serde fixtures distinguish Boolean fields
by giving each its own true row and exercise every enum constructor. A matching swap
in both codecs passes the echo and fails the projection test. A mistake confined to
the encoder can pass the projection test and fail the echo. Serde, the test harness
and its expected fixture values remain trusted. Generated cases provide sampled evidence.

## The edge cache headers (B400h)

### What is modeled

`Trovato/EdgeCache.lean` mirrors the header decision of the edge cache
middleware, `crates/kernel/src/middleware/edge_cache.rs`, step for step:
`parse_directive` and `parse_directives` (a plugin's `Cache-Control` read
against the allowlist), `CacheControl::with`, `CacheControl::tightened` and
`merge_plugin_cache_control` (the merge), `render_cache_control`,
`merge_vary_cookie`, `decide`, and the layer's two halves `prepare_headers` and
`write_decision`, composed as `cache_layer_headers` composes them (`layer`).
Header values are their characters, read the way the Rust reads them:
`Cache-Control` split on the commas outside quoted strings (`splitQuoted`, for
`split_members`), `Vary` on every comma, members trimmed of space and tab,
names compared with ASCII case folding. A qualified `private="..."` or
`no-cache="..."` reads as the unqualified directive.

The input is what the layer reads: the request's method (GET or HEAD or not),
session cookie and `Authorization`; the response's status (200 or not), HTML or
not, `Set-Cookie`, language fixed by the URL or not; whether the response is a
plugin's; its `Cache-Control` lines (a kernel handler's or a plugin's) and a
kernel handler's `CacheControlIfSetsCookie`; its `Vary` lines; and the two
settings. How the session cookie is found among the `Cookie` lines, and how a
plugin's header map becomes `Cache-Control` lines (`apply_plugin_headers`), are
checked by the differential test, not modeled.

### What is proven

`Trovato/EdgeCacheTheorems.lean`, each theorem about the model's `layer`:

1. **Privacy** (`privacy`). When the request carries a session cookie or
   `Authorization`, its method is not GET or HEAD, or the response sets a
   cookie, the response leaves with exactly `private, no-store`: it carries
   `private` and `no-store` and no `public`, `s-maxage`,
   `stale-while-revalidate` or `stale-if-error`, whatever a plugin sent. A
   kernel handler's own header is theorem 6's, not this one's.
2. **Only tighten** (`only_tightens`). For every plugin header and every
   request, the output is at least as strict as the plugin's header in the
   order no-store, private, public, and every `max-age` or `s-maxage` it
   carries is at most each one the plugin gave. A plugin header in which
   nothing parses sets no ceiling: the kernel then decides as if the plugin had
   sent none.
3. **Coherence** (`coherence`). A response this layer sets `Cache-Control` on
   carries at most one such header; it parses back to exactly the directives
   written, and they hold no contradicting pair (`public` with `private`,
   `public` or `s-maxage` with `no-store`).
4. **Preservation** (`preservation`). An anonymous, cookie free GET or HEAD
   whose plugin header parses, is on the allowlist and is already coherent (no
   contradicting pair, no duration given two values) keeps exactly the
   plugin's directives, so caching for anonymous traffic is not lost. Outside
   those two conditions the ruling itself changes the header (`public, private`
   becomes `private`; the smaller of two `max-age` wins), so the theorem cannot
   hold there.
5. **Malformed input** (`malformed_dropped`). A member that fails to parse or
   is not on the allowlist never appears in a `Cache-Control` this layer
   writes.
6. **Kernel handlers unchanged** (`kernel_handler_unchanged`, `vary_kept`). A
   response whose `Cache-Control` came from a kernel handler leaves with exactly
   that header (its `CacheControlIfSetsCookie` swap included, as before) and
   its `Vary` as set. On every response, `Vary` is left as it was, or keeps
   every dimension it held (ignoring ASCII case) and carries `Cookie` exactly
   once.

The stated assumptions:

- HTTP caches obey RFC 9111 for the directives modeled (`public`, `private`,
  `no-store`, `max-age`, `s-maxage`, `stale-while-revalidate`,
  `stale-if-error`); the CDN itself, the purge path
  (`tla/EdgeCacheDrain.tla`) and cache generations are not modeled.
- The two settings are `u64` in the Rust; theorems 3 and 5 assume
  `EDGE_CACHE_MAX_AGE` and `EDGE_CACHE_S_MAXAGE` at most `u64::MAX`.
- Theorems 1, 3 and 5 are about responses whose `Cache-Control` no kernel
  handler set; a kernel handler's header is left as it answered (theorem 6),
  as before B400h.

### How it is held to the Rust

`trovato_spec --edge-cache` reads one JSON input per line and writes the
`Cache-Control` and `Vary` lines `layer` leaves.
`crates/kernel/tests/edge_cache_lean_differential_test.rs` generates requests
(methods, `Cookie` lines with the session cookie sometimes in a second line,
`Authorization`) and responses (status, content type, `Set-Cookie`, language,
a kernel handler's lines or a plugin's header map with names in mixed case and
values valid, qualified, contradicting, malformed, unknown, out of range,
quoted with commas inside and repeated; `Vary` values with bytes past ASCII),
runs the Rust `cache_layer_headers` (and `apply_plugin_headers` for a plugin),
and compares its headers with the oracle's. The model is given the facts the
generator knows it built, so the Rust's own reading of the raw headers is
checked too. It also replays the counterexamples to B489's merge by hand.

## The anonymous page cache (B400s)

### What is modeled

`Trovato/PageCache.lean` mirrors the shared page cache of B313 step for step:
the request gate and the key (`lookup_key` and `entry_key`, in
`crates/kernel/src/middleware/page_cache.rs` and `crates/kernel/src/cache/page.rs`),
the lookup (`PageCache::read`: the entry and the purge counter; then
`LookupRead::check`: the versions of the entry's tags and the epoch, and the
delete of a stale entry), the store gate
(`storable`, which `store_after_render` calls with what the edge cache layer's
`prepare_headers` gathered), the store (`PageCache::prepare_store`: `HSETNX`
of the epoch, the purge counters and the versions read in one transaction;
then `PreparedStore::commit`: the `SET`), and the invalidation (`cache::page::invalidate`, one `HINCRBY` a field
and one `INCR` of each purge counter it raises, in one transaction), which the purge drain
calls and `cache::clear_everywhere` calls twice (`clearEverywhere`).

Since B644 every tag is scoped to its site. A page of a site is checked
against each tag it was built from twice (`fieldsOf`, the Rust
`cache::page::entry_fields`): in the site's form (`Field.site`, the field
`<site>/<tag>`), which a purge of that site raises, and as it is
(`Field.net`), which a purge of every site raises. The purge counters are
scoped the same way: one per site (`page:v2:purges:<site>`) and one for every
site (`page:v2:purges:net`); a lookup and a store read the pair its site
depends on (`countersOf`). An invalidation is the drain's batch as
`edge_cache::Pending` builds it: each element the tags of a purge of one site
or of every site, or everything (`all`). It raises the fields of each tag in
the form of its purge, the counter of each site a purge names a tag of, and
the network's counter when a purge of every site names one or everything is
purged.

The shareability rule is not restated: `Trovato/EdgeCache.lean` names its two
halves (`requestMayBeShared`, `DecisionInput.couldBeShared`,
`DecisionInput.pageCacheable`, as `edge_cache.rs` names them) and proves its
`decide` asks `couldBeShared` for its public answer, as the Rust does, and
answers `Public` exactly when the rule passes (`decide_public_iff`).
The page cache model reads the response through `EdgeCache.decisionInput` and
`EdgeCache.prepare`, the same functions the B400h theorems are about.

Redis is its keys: the entries, the version hash with its epoch field, and the
purge counters. Each Redis call the Rust makes is one atomic step, as Redis runs
it. A request is up to five steps other requests may come between: its
lookup (the entry and the purge counter; with no entry its render begins,
holding the counter it read), its check (the versions: a hit, or the render
begins holding the counter the lookup read), its evict (the delete of a stale
entry, only while it is still the one read), its store and its commit (the
`SET`). The Rust sends the check and the evict from one call, and the store
and the commit from one; the model lets anything run between them. A run is any list of steps of any number of requests, with
invalidations and expiries anywhere among them. Two ghosts, read by no Rust
code, state the theorems: the step at which an entry's versions were read
(`Entry.stamp`) and the step at which each tag was last invalidated
(`State.lastBump`).

### What is proven

`Trovato/PageCacheTheorems.lean`, every theorem about every run from an empty
Redis (the invariant `Inv` holds of every state a run reaches, `inv_reachable`):

1. **Never personal** (`never_personal`). A lookup returns a stored entry only
   for a `GET` or `HEAD` request with no session cookie and no `Authorization`:
   a check that hits answers a lookup, found in the run, of such a request.
2. **Never ineligible** (`never_ineligible`, `stored_entries_eligible`). An
   entry is stored only when the full shareability rule passes (the request
   half and the response half, and no handler `Cache-Control`), the body's size
   is known and within the cap, and the path and query are within their
   limits; and every entry in the cache was stored so.
3. **Key separation** (`key_separation`, `key_preimages_differ`,
   `encodeParts_injective`). Two requests that differ in tenant, resolved
   scheme, host (ignoring ASCII case), path or raw query get different pre
   hash encodings (`key_preimages_differ`: each part length prefixed with
   eight big endian bytes, proven injective), and so different keys given
   that SHA 256 has no collision between those two encodings, a hypothesis
   of the theorem about those two inputs alone, not an axiom.
4. **Freshness** (`freshness`, `freshness_stored_before`, `freshness_site`,
   `freshness_network`). Once an invalidation of field `f` has completed, no
   later check returns an entry that carries `f` and was stored, decided and
   not yet written, or found by a lookup, before it. Per site: once a purge of
   site `s` naming tag `t` has completed, no later check returns an entry of
   `s` built from `t` whose versions were read before it; once a purge of
   every site naming `t` has, no entry of any site built from `t`
   (`hit_fields`, `stored_fields`: every entry's fields are its recorded tags
   in both forms of its own site).
5. **No race** (`no_race`). For any interleaving, a render whose lookup came
   before an invalidation reaching its page, which completes before its
   store, never stores, whether the render began at the lookup or at its
   check. An invalidation reaches it when it raises the network's counter (a
   purge of every site, or of everything), whatever else the request did; or
   when it raises the counter of the request's own site, for a request that is
   new at its lookup, as every request of the Rust is. With theorem 4, no
   entry outlives a purge of a tag it carries, of its site or of every site.
6. **Clear everything** (`clear_everywhere_misses`,
   `clear_everywhere_stored_before`). After `clear_everywhere`, every entry
   stored before it is a miss: every entry carries `site` as it is, which it
   increments.
8. **Site isolation** (`site_isolation`, `site_isolation_stored`, B644). An
   invalidation whose purges name only sites other than `s` (no purge of every
   site, not everything) leaves every entry of `s` exactly as fresh as it was,
   and the counters a page of `s` depends on where they were, so a render of
   `s` in flight still stores. A write on one site empties that site's pages
   and no other's.
7. **Hit equals miss** (`hit_equals_miss`, `present_hist`,
   `layer_hit_eq_miss`). A hit names the store step of the run that made its
   entry, which answered `stored true`; it serves that response's status,
   content type, content language and body (none for a `HEAD`, as on a miss:
   `hitServed`, `missServed`) and records the stored tags, which name the
   same tag header as the tags the miss recorded (the entry's recorded
   tags, not its fields), so the edge cache layer
   leaves the same `Cache-Control`, `Vary` and tag header as on the miss that
   stored it.

Theorem 7 found the one disagreement with the Rust: a page whose handler or
plugin sent `Vary` (a plugin may set it) was stored, and a hit, which carries
only the `Vary: Cookie` the edge layer adds, left other headers than the miss
and served one variant for every value of the header the page named. The
store gate now refuses such a page
(`middleware::page_cache::tests::a_response_that_varies_on_a_request_header_is_never_stored`).

The stated assumptions:

- SHA 256 has no collision between the pre hash encodings of the two
  requests compared (theorem 3's hypothesis, about those two inputs alone;
  collision resistance makes finding such a pair infeasible, and the model
  keys entries by the encoding itself), and every part of a key is shorter
  than `2^64` bytes (a Rust `usize` fits a `u64`).
- Redis runs each call the Rust makes atomically as used: a `MULTI`
  transaction (the store's read, the invalidation) or one command (`GET`,
  `HMGET`, `SET`, the delete script). The lookup's pipelined `GET`s, its
  `HMGET` and its delete are three steps of the model, and the store's
  transaction and its `SET` two, with any step of another request between
  them.
- Redis keeps `page:v2:tags` and the purge counters, which carry no time to
  live. The epoch makes every entry miss if the version hash is lost; losing
  a purge counter is not modeled.
- A field's name is injective on what the kernel records: no site id
  contains `/` (they are UUIDs), and no recorded tag has the form
  `<site id>/<rest>`, so `<site>/<tag>` names one site's tag and a bare tag
  names no site's. The model keys versions by the structured `Field`.
- A write's purge is scoped to the site it is made on
  (`edge_cache::PurgeScope::current`), to the site of what it wrote, or to
  every site (a network setting, a network plugin variable, a shared plugin
  table, a write made outside any site's scope); purging every site is the
  fallback wherever the site cannot be known.
- The settings, the asset and map versions in the key and the reading of
  `Content-Type` as HTML are the same on the miss and the hit (one server, one
  build). The layers between the edge cache layer and the lookup add no
  `Set-Cookie`, `Cache-Control` or `Vary` to a hit (theorem 7).
- Theorem 4 is about invalidations. A write invalidates a page only when it
  records a purge, which the drain applies about a second later, and a clean
  stop applies in a last drain at shutdown. Since B644 every write the kernel
  makes that changes what an anonymous page shows records one (a table of
  them, with the test of each, is in `docs/deployment/cdn.md`, "What a write
  purges"); `crates/kernel/tests/page_cache_purge_test.rs` guards the rows, and a new write
  path to a table public pages read fails a test until it purges or is
  reviewed. What stays stale until `PAGE_CACHE_TTL` ends: output built from
  the clock with no write behind it (the `date_relative` look, the gather
  filters `CurrentTime` and `CurrentDate`, the profile's "member for"); the
  purges recorded in the last second before a crash or a kill; and writes made
  outside the kernel (SQL run by hand).

### How it is held to the Rust

`trovato_spec --page-cache` reads one run per line (the settings and its
steps) and writes the answer of every step, each lookup's with the key's pre
hash encoding. `crates/kernel/tests/page_cache_lean_differential_test.rs`
generates runs of lookups, checks, stores, commits, writes, drains, purges
(batches of purges of one site, of every site and of everything, as the
drain builds them, over requests of more than one site),
clears (each half its own step) and expiries, so other requests' steps fall
between a lookup and its check and between a store and its `SET`;
requests with methods, `Cookie` lines (the session cookie sometimes in a second
line), `Authorization`, the host in any case, the scheme, the tenant (and
`X-Tenant-Id`), the front page's requested path, and paths and queries around
their limits; responses with status, content type, language, `Set-Cookie`, a
handler's or a plugin's `Cache-Control`, `CacheControlIfSetsCookie`, `Vary`,
a plugin's raw document, a map, and bodies of known and unknown size around
the cap, padded with a one byte or a two byte character so a byte limit read
as a character limit would show, some not UTF 8. It runs each against the
Rust (`lookup_key`, `PageCache::read`, `LookupRead::check`,
`edge_cache::page_cache_storable`, `PageCache::prepare_store`,
`PreparedStore::commit`, `cache::page::invalidate`) on a real Redis, database
12, deleting only the keys each case made, and compares every answer with the
oracle's, the key as the SHA 256 of the model's encoding. Of the Rust alone it
also checks that a hit (`hit_response`, run in a tag scope) serves the status,
content type, language, length and whole body the store was given, records its
tags, and leaves the edge headers of the miss that stored it; and that no hit
serves a tag's data from before a write whose purge has completed. The Lean job starts Redis for it.

## Gather paging and the field filter (B400b)

### What is modeled

`Trovato/GatherPaging.lean` mirrors the paging plan of an access checked
Gather, `crates/kernel/src/gather/paging.rs` (B399), for a page asked for by
number alone (a bare `?page=N`): the counting scan of up to `max_scan`
candidates, where the page starts in it (`visible_at`), the windows and their
backfill rounds (`next_window`, `offer`, `end_window`), the scan cap and the
numbers of `PageOutcome` (`capped`, `total`, `total_is_lower_bound`). A row
carries its item id, its sort key and the facts the access rule reads; whether
the viewer sees it is `Trovato.Access.decide_item_access` on those facts,
imported from `Trovato/Access.lean`, never restated. The database is any
answer that lists the rows in `ORDER BY key, id` order (`add_sorts` ends every
Item gather's order on the unique id), so each query may be a different
answer and the proofs show they are one list.

The same file models how `access_item_from_row` rebuilds an item from a
gather row, and the facts `gather_access_facts` reads from an item. A row is
its columns in `SELECT` order, two of which may share a name: the gather's own
fields, under the keys `QueryField::result_key` gives them and holding any
value at all, and then the columns the kernel adds (`Item.accessColumns`), the
base row's `id`, `type`, `status`, `author_id`, `stage_id` and `kind` and its
declared access fields, under reserved names (`_access_id` and so on). The
rebuild reads the reserved names alone, and a row that lacks one is no item.

`Trovato/FieldFilter.lean` mirrors the field projections and the field filter:
`QueryField::result_key`, `field_projection_map` (an explicit `fields.x` key,
nested ones too, maps back to its top level field), `whole_fields_projection_keys`,
the names `apply_field_filtering` asks the field access decision about
(`field_names_to_decide`) and `filter_row_fields`. The decision itself
(`tap_field_access`) is a stand in, `may`: the theorems hold for every answer
it gives.

A request carrying a `page_at` anchor (the link the pager draws past the scan
cap) is not modeled; it is held to "filter, then paginate" by the property
test `a_page_is_filter_then_paginate` in `paging.rs`. The SQL that fetches the
candidates is held to the rule by B401's agreement test.

### What is proven

`Trovato/GatherPagingTheorems.lean` and `Trovato/FieldFilterTheorems.lean`.
Each paging theorem holds for every data set, viewer, page size greater than
zero, page number, scan cap and fetch factor, with at least one backfill round
(`max_backfill_rounds`, 6 by default; `GATHER_ACCESS_MAX_ROUNDS` accepts only a
positive value, and with none no window would ever be read):

1. **Paging equivalence** (`paging_equivalence`). Where the scan reaches the
   page (there are fewer candidates than `max_scan`, or the scan holds every visible
   row through the page's last), page N of the plan is exactly
   `((rows.filter visible).drop ((N-1) * size)).take size` of the rows in
   `ORDER BY key, id` order, and the page is not flagged as capped.
   Past that region (`paging_past_cap`): the page is a prefix of that same
   page, never a row of another, and is flagged `capped` with its total a
   lower bound. One request decides at most `max_scan` candidates, so a page
   whose rows lie past them cannot be counted by number alone; this is the
   documented limit of a bare `?page=N`, and the `page_at` anchor is how a
   reader goes past it. `plan_capped` proves the flag is set exactly outside
   the region.
2. **No denied row escapes** (`no_denied_row_escapes`). Every row of every
   page is one `decide_item_access` allows, inside the region or past it.
3. **No skip, no repeat** (`no_skip_no_repeat_prefix`). For every K, pages 1
   to K laid end to end are a prefix of the rows the viewer may see, with no
   row twice; where page K is in the region (`no_skip_no_repeat`) they are
   exactly the first `K * size` of them.
4. **Reconstruction soundness** (`reconstruction`, `reconstruction_facts`,
   `reconstruction_sound`). For every projection list, whatever its fields
   are called and whatever they hold, the item rebuilt from the row has the
   id, type, author, status, kind, stage and access fields of the full item.
   So it gives the same access facts and the same decision. None of the
   six columns is defaulted (`reconstruction_reads`): a row that rebuilds an
   item holds each of them, and any other row is dropped. A row without the
   access fields rebuilds with none, as when no plugin declares any.
5. **No restricted field escapes.** For every gather's own field list
   (`filter_gather_row` over `QueryField`s): through a `SELECT item.*` row's
   nested `fields` (`gather_star_no_restricted_field`), through every
   projection of the whole `fields` column the gather lists, labelled or not
   (`gather_whole_no_restricted_field`), and through the key of every explicit
   `fields.x` projection it lists, nested paths and labels included
   (`gather_key_no_restricted_field`), no field the viewer may not read is
   left in a filtered row. They rest on `star_no_restricted_field`,
   `whole_no_restricted_field` and `key_no_restricted_field` over the filter's
   inputs, and on `mem_field_projection_map` and
   `mem_whole_fields_projection_keys`: every projection the gather lists is
   in the map the filter reads.

The other theorems in the files are lemmas. `ord_eq` is the one to read: two
answers sorted by the key and the unique id are the same list, so the count
scan and the windows never disagree on a tie.

### How it is held to the Rust

`trovato_spec --paging` reads one paging case a line (rows with their ids,
keys and access facts, each distinct facts value once in `facts_table`, the
page, the size and the bounds) and writes the plan's page and numbers, filter
then paginate's page and whether the case is in the region.
`trovato_spec --fields` reads one field filter case a line (the gather's
projections, the denied field names, the row, whether it has a `type`) and
writes the filtered row.
`crates/kernel/tests/gather_lean_differential_test.rs` generates row sets
with heavy sort key ties, mostly denied and mostly allowed viewers and more
rows than the scan cap, hands them over shuffled, and runs B399's planner
(`plan_page`, through `gather::lean_spec`) and the real field filter on each,
comparing every answer with the oracle's. The Rust arm puts the rows in the
order of the `ORDER BY` the query builder writes for an Item gather
(`lean_spec::rank_order` reads it from the built SQL), so a builder that
stopped ending the order on the id would leave tied rows in the shuffled order
and fail the test. It replays B399's recorded counterexample (1,001 visible
rows, one a page) and its cut short page, and checks `access_item_from_row`
against the full item on generated items: the same item facts, and every
plugin sent the same declared fields with the same values.

## The permission model and token scopes (B400c)

### What is modeled

`crates/kernel/src/permission_model.rs` (B402) is the one decision of what a
principal holds. A principal is the anonymous visitor, a signed in user with
roles, an administrator (a holder of a role with `is_admin`) or the kernel's
background principal (the `system` account), each with the scopes of the API
token it acts through, or none for a session. `effective_permissions` is the
union of its roles' grants (a signed in user gets the implicit authenticated
role and never the anonymous one; the visitor gets the anonymous role and
nothing else), narrowed to the token's scope. `may` is that set, plus the one
bypass: an administrator with no token or a `full` one holds everything, and an
administrator through a narrower token holds what that scope grants. The scope
table is `required_scope` and `scope_grants` in
`crates/kernel/src/auth_scope.rs` (B419c), which the model mirrors too, its
parser of per type permission names included. The write classification
(`WRITE_PERMISSION_MARKERS`, `is_write_permission`) is mirrored as data.

`Trovato/Permissions.lean` mirrors all of it step for step, under the Rust
names. A `BTreeSet` is a list (the model only asks membership), the role
grants map is a list of pairs read with `lookup`, and a role id is its
canonical `Uuid` string.

The access model now takes its permissions from this model. `Trovato.Access.decide`
takes a principal and the site's role grants with the facts: the viewer's
permissions are the role grants `may` allows (`heldPermissions`, proven equal
to `effective_permissions` by `mem_heldPermissions`), its administrator flag is
`bypassesAccess`, its background flag `isBackground`, and it is signed in
unless anonymous. That is what the Rust hands the access rule: `ViewerFacts::of`
reads a `UserContext` whose permissions `effective_rights` has narrowed to the
token's scope and whose administrator flag it has dropped for a token without
`full`. `decide` then runs `decide_item_access` unchanged, so every access
theorem above holds of it. OAuth flows, token storage and expiry are not
modeled: only the step from scope to permissions.

### What is proven

`Trovato/PermissionsTheorems.lean`:

1. **Never more than roles intersected with scope**
   (`token_holder_never_exceeds_roles_and_scope`). For every token holder and
   permission: if the permission is in its effective permissions, a role of
   its grants it and the token's scope allows it; and if `may` allows it, the
   same holds, or a named administrator bypass applied. For every principal,
   token or not, the effective permissions are exactly roles intersected with
   scope (`effective_is_roles_and_scope`), and a token holder that is not an
   administrator may do exactly that (`token_user_may_iff_roles_and_scope`).
2. **Only what is configured, ever** (`only_configured`). For every
   principal, the anonymous visitor included, each permission `may` allows is
   granted by the site's configuration to one of the principal's own roles, or
   a named administrator bypass applied. Nothing else can add one: what a
   principal may do reads only its own roles' grants
   (`may_reads_only_own_roles`), so a grant to another role, a default or a
   plugin's wish for a signed out visitor changes nothing. The anonymous
   visitor holds exactly what the site configured for the anonymous role,
   within its token's scope when it has one, writes included
   (`anonymous_holds_exactly_its_role`,
   `anonymous_session_holds_exactly_its_role`); a write by the repository's
   classification reaches it only from that role, and none does when that role
   has none (`anonymous_writes_only_from_its_role`). A signed in user never
   holds the anonymous role (`signed_in_never_holds_anonymous_role`).
3. **Bypasses only where named** (`bypass_only_admin`). The access bypass
   belongs exactly to an administrator with no token or a `full` one. The
   background principal has none and may do exactly its effective permissions
   (`background_has_no_bypass`); neither has any principal that is not an
   administrator (`no_bypass_outside_admin`); an administrator through a
   narrower token has no bypass and may do what that scope grants
   (`narrow_admin_holds_only_its_scope`).
4. **Narrowing a scope is monotone** (`narrower_ceiling_never_more`). A token
   whose ceiling is no higher than another's (`noWider`, the order of
   `Scope.rank` that `scope_grants` reads) never yields an effective permission
   or a `may` the wider one lacks. Narrowing covers both dropping scopes from
   the list (`narrower_scope_never_more`, through `noWider_of_sub`) and
   replacing a scope with a lower one, `content:write` with `content:read` or
   `full` with `content:write` (`lower_scope_noWider`). No token yields more
   than the same principal's session (`token_never_widens_session`).

`Trovato/Main.lean` composes the two models:

- **Access is allowed only by roles within scope, or a named path**
  (`access_allowed_only_by_roles_and_scope`). For any principal, role grants
  and item facts, when `decide` allows, either the step was the
  administrator bypass and the principal's bypass is in force, or a group
  role granted it (`GroupAllow`), or a plugin granted it (`PluginGrant`), or
  the media rule granted the signed in author a view of their own media item
  (`MediaOwn` on a view) or a view of a media item that an item the viewer may
  view uses (`MediaUsedBy`), or the comment rule granted, on an item the viewer
  may view, a view of a published comment (`CommentPublished`) or of their own
  to its signed in author (`CommentOwn` on a view), or a plugin granted another
  operation on a comment that no plugin denies (`CommentPluginGrant`), or the
  menu link rule granted the holder of the permission the link names, which one
  of the principal's roles grants within its token's scope (`LinkAdminister`),
  or a view of an enabled link on Live to who may follow it (`LinkFollow`), or the
  translation rule granted what the viewer may do with the original
  (`OriginalGrant`: a view of a published translation, `TranslationPublished`,
  the view and the writes to who may edit it, `TranslationEdit`, the deletion to
  who may delete it, `TranslationDelete`), or the step that allowed read a site permission
  (`stepReads`: `access content` for the published fast path, a `ROLE_GRANTS`
  permission for the role steps, `view own unpublished content` for its step,
  and the media rule's `administer media`, `create media` and, for the
  operation at hand only, its any and own permissions: `access media overview`
  or `edit any media` for a view, `edit any media` or `edit own media` for an
  update, `delete any media` or `delete own media` for a delete, which
  `stepReads_media_by_operation` pins; and the comment rule's `administer
  comments`, `post comments` and, for the operation at hand only, `edit any
  comment` or `edit own comments` for an update, `delete any comment` or `delete
  own comments` for a delete, which `stepReads_comment_by_operation` pins) that one of the principal's
  roles grants, that its token's scope allows, and that `may` allows. The
  anonymous visitor has no bypass, so its site permission is always one the
  site configured for the anonymous role, and it is nobody's author
  (`anonymous_access_only_by_configured`).
  Group role grants, plugin grants, the media rule's use by a viewable
  item, the comment rule's published comment on a viewable item and the menu
  link rule's view of a link the viewer may follow are configured outside the site role table and are not narrowed by a token's scope inside the access rule; the
  tool invoker refuses writes to a token without `content:write`
  (`tools::invoke`), which is not modeled here.

  The named paths that read no site permission cannot be dropped from the
  theorem: the access rule allows through them with no permission held, so the
  shorter statement (an in scope role permission or the bypass, nothing else)
  is false of the Rust and of the model alike. For example, a signed in user
  with an empty token and no role grants is allowed a published item whose
  stage is readable and whose groups govern nothing when a plugin answers
  Grant (`PluginGrant`), and the author of a media item may view it with no
  permission at all (`MediaOwn`).

  The access rule reads the viewer's permission set, not `may` itself. The two
  agree for every principal but one: an administrator through a token
  narrower than `full`, for whom `may` allows everything the scope grants,
  while the access rule sees only the role grants the scope keeps. The Rust
  does the same (`has_permission` in `crates/kernel/src/access/decide.rs`
  reads `ViewerFacts::permissions`, the `effective_rights` set), so the model
  mirrors it, and such an administrator gets no more from the access rule than
  its roles grant within the scope.


### How it is held to the Rust

`trovato_spec --permissions` reads a principal, role grants, a list of
permission names and the plugin declared writes, and writes the roles, the
effective permissions, the ceiling, the flags and, per permission, `may`, the
scope test, the required scope and the write classification.
`crates/kernel/tests/permission_lean_differential_test.rs` generates every
kind of principal with random roles and tokens (an empty token included),
random role grants and permission names (every name the scope table lists,
every shape its parser reads and near misses, free text), and compares each
answer with `Principal`, `effective_permissions`, `may`, `required_scope` and
`is_write_permission`.

`trovato_spec --access-principal` reads a principal, role grants and access
facts and writes `decide`'s answer. The access differential test's
`the_rust_rule_and_the_lean_model_agree_for_generated_principals` generates
principals and role grants with the facts, builds the Rust viewer from the
permission model, checks it against the request path itself (the role union
in a `UserContext`, narrowed by `effective_rights` and read by
`ViewerFacts::of`), and compares `decide_item_access` on it with the oracle.
The earlier facts based test stays, so arbitrary viewer facts are still
compared too. `every_principal_kind_and_deciding_step_is_compared` searches the
same generators with a fixed seed, on the Rust alone, for one case of each
principal kind and deciding step pair that matters (a user allowed by an own
grant, the background principal by an any grant, a token holder by a role
grant, and the rest) and compares each with the oracle, so every run covers
them whatever its case count.

## Publishing a stage (B400f)

### What is modeled

`plan_publish` in `crates/kernel/src/stage/plan.rs` decides a stage publish: from
a snapshot of the stage, of Live and of the other stages, and a resolution
(Cancel, skip all, overwrite all, or a choice per entity), it makes the
conflicts and either a cancel or the ordered writes.
[`docs/design/stage-workflow.md`](../docs/design/stage-workflow.md) section 9
says why it decides as it does.

`Trovato/StagePublish.lean` mirrors it function for function under the Rust
names: the conflicts, what each resolution skips, the item whose deletion is
held for a skipped alias or menu link, the rows that go with a deleted item and
the ones that stay with a kept one, and the menu links that move once what they
hang under has. A `Uuid` is its 128 bit number, with the text the kernel writes
for it, as paths and conflict keys are text; `item_of_path` is modeled with
every form it reads. A `BTreeSet` is an ordered list without repeats. A
conflict's label, which only a person reads, is left out. A translation of an
item the stage moves or deletes goes with it, so it has no step of its own: the
model holds which item it is of and whether it was added or changed after the
stage recorded that item's deletion (`translated_since`), which the loader reads
from versions or times (`ItemDeletion::precedes` in
`crates/kernel/src/stage/hosted.rs`, held by its unit tests and `hosted_items_test`).

`apply` then runs the steps, one after another, over a small database: items
(stage and revision), aliases (stage, site, path and source) and menu links
(stage, site, path and parent). Each step does what `execute_steps` does to
those rows, a deleted menu link handing its children to its own parent
included (`MenuLink::delete_in`). The rows a step writes that refer to none of
these (claims, the search queue, deletion records) are not modeled, nor are
config and categories, which a publish never plans.

### What is assumed of the starting state

Three theorems speak of the database a publish starts from, so each names what
it takes for granted, and `the_assumptions_are_met` shows a state that meets
all of it.

- **The snapshot is what the database holds** (`Reads`): every row of the stage
  and only those, the Live aliases and menu links of the items it deletes, the
  links above its own. That is what `load_snapshot` and `load_live`
  (`crates/kernel/src/stage/execute.rs`) read, under the locks that keep it so
  until the commit.
- **The menu is a tree, and a link's parent is on Live or on the link's own
  stage** (`MenuRules`). The constraint trigger `item_menu_link_stage`
  (migration `20270102131531_incompatible_menu_links_into_items_checks`)
  enforces the second half for every writer. The first half, no loop, is kept by
  the kernel: each of its writes of a link holds the lock on the menu and checks
  the tree (`crates/kernel/src/content/menu_tree.rs`). Data
  from before that rule may break it; the plan then holds the links back,
  which the differential test covers, and the theorems say nothing of it.
- **A row is one row** (`Storable`): on one stage, read once, with an alias path
  that starts with a slash (`normalize_path` in
  `crates/kernel/src/models/url_alias.rs`), and a stage records the deletion of
  a Live alias or menu link only, never of one of its own rows
  (`crates/kernel/src/stage/undo.rs`, the one writer of those records).

### What is proven

`Trovato/StagePublishReferences.lean`:

1. **Reference order** (`every_reference_is_written_first`). Whenever a step
   runs, what it refers to is already there. The item a moved alias leads to is
   on Live; so is the item a moved menu link leads to, no alias the link leads
   through still waits on the stage, and the link hangs at the top level or under a
   link on Live, after the deletes have handed it on. The item of a published
   revision is on Live. `steps_run_in_phase_order` says it of the phases: all
   items before all aliases and menu links.
2. **No dangling reference** (`a_publish_leaves_nothing_dangling`). After any
   publish, with any resolution, a Live alias or menu link leads to an item on
   Live, unless it already led nowhere before; and the menu is still a tree
   whose Live links hang under Live ones. So a site whose references all lead
   somewhere stays one (`a_publish_keeps_references_closed`). A menu link may
   lead through an alias: when its page is deleted the link goes too, unless
   another Live alias of that path still serves it
   (`no_menu_link_outlives_its_alias`). Not covered: a stage that deletes only
   the alias, not the page, leaves a menu link through it, as deleting an alias
   by hand does. The link then leads to an address nothing serves.

`Trovato/StagePublishTheorems.lean`:

3. **Cancel** (`cancel_writes_nothing`). With any conflict, Cancel has no steps,
   and nothing else ever cancels.
4. **Skip** (`skip_writes_nothing`). No step writes a skipped item, alias or menu
   link, nor what leads to one (`LeftAlone`): a staged alias of a skipped item, a
   staged menu link to a skipped item or through a staged alias that stays, and
   every Live alias and menu link of an item whose deletion is skipped, whether
   or not the stage recorded their deletion too. An item is skipped too when the
   plan holds its deletion back for a skipped alias or menu link (`Skipped`,
   which reads it from the plan's own conflicts). Nor does anything move under a
   menu link that stays (`nothing_moves_under_a_link_that_stays`), and a menu
   link through an alias whose own deletion is skipped goes only by its own
   record (`a_skipped_alias_deletion_keeps_its_links`). Two things are changes
   of their own and may still be written: the recorded deletion of a Live alias
   or menu link whose item the stage only edits, and the deletion of a link
   under a skipped one, when that link's own page is deleted. What is left alone
   keeps every column (`what_is_left_alone_stays_as_it_was`, in
   `StagePublishReferences.lean`), with one exception: when the publish deletes
   the parent of a menu link that stays, the link hangs under the nearest link
   above it that stays, or at the top level, as after any menu link delete.
5. **Conflicts are complete** (`every_change_elsewhere_is_reported`). An item, an
   alias path or a config entity the stage changes and another stage changes
   too is reported, and so is one that changed on Live after it was staged: an
   item with a pending revision or a recorded deletion, a translation that a
   recorded deletion of its item would take, a recorded deletion of
   an alias or menu link, and config. **And sound**
   (`every_reported_change_has_a_cause`): a report of either kind always names
   something changed elsewhere. The Rust means both; a change on Live in the
   same second as the staged one counts as after it, on purpose.
6. **Containment** (`the_plan_names_only_the_stage`). Each step names a row the
   stage holds, a revision or a deletion it recorded, or an alias or menu link
   of an item the same plan deletes. Config and categories are never written.

`Trovato/Main.lean` joins the publish with the access model, which it takes as
it is (`Access.decide`):

7. **Publishing shows nothing that access does not grant**
   (`after_a_publish_access_still_decides`). Afterwards a viewer sees an item
   only if the item is there and `decide` allows the view on the stage it is now
   on, at the revision it now has. A viewer who did not see an item before sees
   it after only because the publish moved to Live, or published the revision
   of, that item or one it is seen through (the item a comment is on, or one
   that uses a media item), and that item was the stage's and was not skipped
   (`a_publish_shows_only_what_it_publishes`). An item left on an Internal
   stage stays hidden from the anonymous visitor
   (`a_publish_never_shows_staged_work_to_anonymous`). What access reads besides
   the row (an item's facts at a revision, the stages, the groups and roles) a
   publish does not write, and the model holds it fixed (`Site`).

### How it is held to the Rust

`trovato_spec --publish` reads a snapshot and a resolution as the Rust writes
them and answers with the plan.
`crates/kernel/tests/stage_publish_lean_differential_test.rs` generates
snapshots a loader could have read, from few enough items, paths and stages that
they meet, and compares the conflicts, in order, and the steps, in order. A
conflict, a conflict the resolution skips, an item the plan deletes that a Live
alias leads to and one a menu link leads to are each in at least a quarter of
the cases, and every kind of conflict and step, a held menu link and a menu loop
from old data in at least one in a hundred; the test prints the shares and fails
when one is short. `apply` is held to the Rust by reading: it is checked by no
generated case, though the integration tests of `stage_workflow_test` and
`zz_stage_undo_test` run the real steps against PostgreSQL.

## Building and running locally

Install elan (`curl -sSfL https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh | sh`);
`lean-toolchain` pins the Lean release and lake fetches it.

```sh
cd verification
lake build                                 # the model, the proofs, the oracle
lake env lean scripts/check_axioms.lean    # the axiom check
lake exe trovato_spec --schema > schema.txt  # after changing a structure

cd ..
TROVATO_SPEC_BIN=$PWD/verification/.lake/build/bin/trovato_spec PROPTEST_CASES=20000 \
  cargo test -p trovato-kernel --test access_lean_differential_test \
  --test edge_cache_lean_differential_test --test gather_lean_differential_test \
  --test page_cache_lean_differential_test --test permission_lean_differential_test \
  --test stage_publish_lean_differential_test -- --nocapture
```

The page cache test also needs Redis (`REDIS_URL`; it uses database 12).

Without `TROVATO_SPEC_BIN` the differential test skips itself, so `cargo test`
passes on a machine without Lean.

## Where it runs

The job is defined once, in `.github/workflows/lean.yml`: the build, a grep for
`sorry`, `admit` and `native_decide`, the axiom check and the differential
test. The "CI" workflow calls it as its `Lean` job (the check reads
`Lean / Lean proofs and differential test`), with 20,000 cases, on every pull
request and every push to `main` that CI runs on. A red Lean job turns that CI
run red like any other job: a proof no longer builds, a proof uses `sorry` or
an axiom beyond Lean's standard three, or the Rust rule and the model disagree
on some generated facts. The next section says what to do about each.

`lean.yml` also runs on its own every night with a million cases, outside CI,
so the nightly does not rerun the rest of CI. Read the failed step first. If the differential
test reports a disagreement, the larger sample may have reached a case the CI
run missed. Use the printed facts to reproduce it. For an installer, build or
timeout failure, start with that step's log. Run it by hand with
`gh workflow run lean.yml --ref <branch>` (add `-f cases=<n>` for another
case count).

## When something fails

- **A theorem stops building.** The model changed in a way that breaks a
  guarantee, or the proof relied on the old shape of a definition. Read the
  unsolved goal: if the guarantee no longer holds, the change to the rule is the
  thing to question, not the theorem. Never weaken a statement to get it
  through.
- **The differential test reports a disagreement.** It prints the facts as
  one JSON line. Run that line through `trovato_spec` and through
  `decide_item_access` to see the two answers, then decide which is right. If
  the Rust is wrong, fix the Rust. If the Rust is right (an intended change to
  the rule), change `Trovato/Access.lean` the same way, then repair the proofs,
  and if a theorem is no longer true, say so in the pull request and restate it
  deliberately.
- **The schema test fails.** A field or variant was added on one side only.
  Add it to the Lean structure (and to `Trovato/Json.lean`), regenerate
  `schema.txt`, and decide whether the rule reads the new fact; if it does, the
  model's steps change too.


## Nightly kernel checks

The replay checker bundled with Lean rechecks each compiled project module in a
fresh process, including its private declarations. The independent Rust kernel
nanoda checks every project theorem and its transitive dependencies exported by
Lean's bundled lean4export. The axiom allowlist contains `propext`,
`Classical.choice` and `Quot.sound`. The nightly job caches binaries by source
revision. A manual Lean workflow run enables the same steps with
`-f independent_check=true`.

From the verification directory, with elan, git, Python 3 and Cargo installed,
run the following commands. The build verifies the Lean and nanoda commit pins.

```sh
lake build
scratch=$(mktemp -d)
git clone https://github.com/ammkrn/nanoda_lib "$scratch/nanoda"
git -C "$scratch/nanoda" checkout --detach 7aa17cf6d5aca6a298db935f5a317076db2d1e25
scripts/checkers/build.sh "$scratch/bin" "$scratch/nanoda"
lake env python3 scripts/checkers/run.py "$scratch/bin" replay
lake env python3 scripts/checkers/run.py "$scratch/bin" nanoda
```

A replay rejection names the declaration that Lean could not reconstruct.
A nanoda rejection identifies the first rejected declaration in the exported
dependency order. Reproduce with the pinned versions before changing a proof.
A resource limit means the checker could not finish. An installation or export
failure means the downstream kernel check did not run.
