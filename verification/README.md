# Verification

Two kinds of model of Trovato live here:

- `tla/`: TLA+ specifications of cache generations and the edge cache purge
  drain, model checked by `scripts/tla-check.sh` (B405).
- The rest of this directory: Lean 4 models of the item access rule (B400a)
  and of the edge cache headers (B400h), with proofs of what they guarantee.
  This README is about those; the edge cache model has its own section,
  [The edge cache headers](#the-edge-cache-headers-b400h).

## What is modeled

`decide_item_access` in `crates/kernel/src/access/decide.rs` decides whether a
viewer may view, update or delete an item. It is a pure function of
`AccessFacts`, a sequence of steps where the first that decides is the
answer: the administrator bypass, the item's kind (BG11 part 6: an item of any
kind but content is decided by its kind's rule alone, and denied until that
rule lands), the stage, group rules, the published fast path, the plugins'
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
   stage step on content, by the Kind step on any other kind.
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
   but content is denied, at the Kind step, to every viewer but the
   administrator: whatever they hold, no role grant for content (`view any
   content`, `edit any content`, `{op} any {type}`), no plugin, no group and no
   stage reaches it, and the background principal is no exception. So a form
   submission is never visible to a viewer without a grant on its form, the
   administrator aside (no kind has a grant yet). Its corollary
   (`allowed_only_admin_or_content`): whatever is allowed is the
   administrator's or a content item's; and on a content item the Kind step
   decides nothing (`content_passes_the_kind_step`), so theorems 1 to 7 are
   about content as they were.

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
  --test edge_cache_lean_differential_test -- --nocapture
```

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
