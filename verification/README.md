# Verification

Two kinds of model of Trovato live here:

- `tla/`: TLA+ specifications of cache generations and the edge cache purge
  drain, model checked by `scripts/tla-check.sh` (B405).
- The rest of this directory: a Lean 4 model of the item access rule, with
  proofs of what it guarantees (B400a). This README is about that one.

## What is modeled

`decide_item_access` in `crates/kernel/src/access/decide.rs` decides whether a
viewer may view, update or delete an item. It is a pure function of
`AccessFacts`, a sequence of six steps where the first that decides is the
answer: the administrator and background bypass, the stage, group rules, the
published fast path, the plugins' `tap_item_access` answers, and the site role
permissions.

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
   visitor is denied every operation on an item on an Internal stage.
3. **Unpublished items** (`unpublished_view`). Viewing an unpublished item is
   never decided by the published fast path, and is allowed exactly when one
   of six steps decides it with its condition holding: the bypass (the
   administrator or the background principal); a group allow (a governing group
   grants the view, and the viewer is not anonymous on an Internal stage); a
   plugin grant (some plugin answers `GrantUnpublished`, none denies, and no
   group governs the item; a plain `Grant` does not open an unpublished item); `view any content`, `view any {type}` or `view {type} content`; the
   signed in author holding `view own content` or `view own {type}`; or the
   signed in author holding `view own unpublished content`. Proven both ways.
   The converse is also stated from the facts alone
   (`unpublished_view_allowed_when`): when the facts open one of the six ways in
   and no earlier step closes it, the view is allowed. Its corollary
   (`anonymous_never_sees_unpublished`): an anonymous visitor with no plugin
   `GrantUnpublished`, no group allow and none of those role permissions never sees an
   unpublished item.
4. **A plugin's Deny** (`plugin_deny_wins`). A plugin's Deny beats every role
   grant. The only answers other than that Deny are the ones an earlier step
   gives: the bypass, the stage step, group rules on a governed item (unreadable
   group facts included), and the published fast path. On an item none of those
   decide, the answer is the plugin's Deny.
5. **Private groups** (`private_groups`). For a view of an item that is content
   in at least one group whose type governs `view`, by a viewer who is not the
   administrator, not the background principal and does not hold `bypass group
   access`: the answer is an allow only through group rules, and every group
   that allows it is one where the viewer is an active member or whose type is
   not private. Its two limits are part of the theorem: a group whose type does
   not govern `view` hides nothing (the answer is what it would be with no
   groups at all), and the administrator, the background principal and `bypass
   group access` skip group rules (likewise). Its corollary
   (`private_group_content_hidden`): when every governing group holding an item
   is private, an outsider, a pending member and an invited member never see
   it. The theorem is about content, an item that is not itself a group. An
   item that is itself a group is decided by its own type's rules alone
   (`group_item_ignores_enclosing_groups`): the groups it is listed in change
   nothing, so a private group does not hide a group item listed in it when the
   item's own type does not govern `view`
   (`private_group_does_not_hide_a_group_item` gives such a case).
6. **More grants never take access away** (`more_grants_never_deny`). A viewer
   with more site permissions, more site roles or more individual group roles
   is allowed whatever they were allowed before, with one exception, proven
   exactly: gaining `bypass group access` skips group rules, so an item that
   only a group allowed may then be denied. `bypass_group_access_can_deny` shows
   the exception happens.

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
  unpublished items each appear in at least a quarter of cases, and every step
  decides some), streams them to `trovato_spec`, and compares each answer with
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
  cargo test -p trovato-kernel --test access_lean_differential_test -- --nocapture
```

Without `TROVATO_SPEC_BIN` the differential test skips itself, so `cargo test`
passes on a machine without Lean. CI's `Lean` workflow runs all of the above on
every pull request and on `main` with 20,000 cases, and nightly with a million.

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
