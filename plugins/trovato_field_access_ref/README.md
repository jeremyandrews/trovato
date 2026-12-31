# trovato_field_access_ref — reference `tap_field_access` plugin

The canonical implementation of the FR-8 **`tap_field_access`** tap. It is a
real, enableable plugin (not a test-only fixture) that downstream products —
**Cairn**, **Argus**, **Ritrovo** — copy as the starting template for
field-level access control.

## What it demonstrates

`tap_field_access` is **batched and deny-wins** (design
`fr-8-field-access-and-retrieval-layer.md` §2). One dispatch carries a
`FieldAccessBatchInput { user{user_id,authenticated,permissions}, item_type,
operation, fields[], item? }` and returns a `FieldAccessBatchResult { decisions:
map<field, "Allow"|"Deny"|"NoOpinion"> }`. The kernel aggregates `Deny`-wins
across all implementing plugins; a field that is absent or `NoOpinion` in a
plugin's **answer** is visible.

**It fails closed**, because only the plugin knows which fields it guards:

- While it is enabled and did not load, the kernel hides every field of every type
  from everyone but administrators, until the plugin is repaired or disabled and the
  server restarted. The log, **Plugins** (`/admin/plugins`) and `trovato plugin list`
  say so.
- When it loaded and fails to answer once, the kernel hides every field for the rest
  of that request alone, and asks again on the next. The log says so, and **Plugins**
  names it until the server restarts.

This plugin implements three patterns. A decision is a pure function of the
viewer, the type, the field, the operation and the optional `item` block (the
groups holding the item and the viewer's roles in each): no item id and no
field value is ever sent.

| Pattern | Rule kind | Example (default rules) |
|---|---|---|
| **Ritrovo role** | field on a type requires a permission | `person.ssn` needs `"view pii"`, `person.salary` needs `"view salary"` |
| **Cairn encryption-tier** | field on a type has a sensitivity tier; viewer needs clearance ≥ tier | `record.secret_notes` = tier 3, `record.top_secret` = tier 5; clearance is `max N` over `"clearance N"` permissions |
| **Group role** | field on a type requires a role of a group holding the item | `trip_day.private_note` needs `trip/crew`; `trip_day.family_note` needs `trip/family` or `trip/crew` |

A governed field the viewer may see returns `Allow`; one they may not returns
`Deny`; an ungoverned field is omitted (`NoOpinion`). If a field is governed by
both patterns, `Deny` wins.

## Rules come from `variables` config

Rules are read from the plugin's `field_rules` variable (JSON), falling back to
the baked-in `DEFAULT_RULES` in `src/lib.rs`. Because the kernel flushes the
shared field-access cache on any plugin `variables` write (design amendment α),
an admin editing `field_rules` takes effect on the **next request** — there is
no ≤5-minute staleness window.

`field_rules` shape:

```json
{
  "role_rules": { "<item_type>": { "<field>": "<required permission>" } },
  "tier_rules": { "<item_type>": { "<field>": <minimum clearance tier> } },
  "group_role_rules": { "<item_type>": { "<field>": ["<group_type>/<role>", ...] } }
}
```

## Building

Built like every plugin cdylib, for `wasm32-wasip1`:

```bash
cargo build -p trovato_field_access_ref --target wasm32-wasip1 --release
cp target/wasm32-wasip1/release/trovato_field_access_ref.wasm plugins/trovato_field_access_ref/
```

CI builds and copies it before the test job (the `.wasm` is gitignored). The
freeze-supporting integration test `crates/kernel/tests/field_access_plugin_test.rs`
drives this plugin through the real kernel dispatch, validating the frozen batch
schema end-to-end before PF-5.

## Capabilities

`host_interfaces = ["logging", "variables"]` — `logging` is referenced by the
`#[plugin_tap]` macro; `variables` is used to read `field_rules`. Declared
exactly (WASM-1 deny-unless-declared), derived from the compiled `.wasm` imports.
`default_enabled = false` — enable it explicitly to opt a site into the example
rules.

## Group role rules

`group_role_rules` keys a field on the roles the viewer holds in the groups
that hold the item. A rule lists `group_type/role` names. The field is allowed
when, in any group of the item's `item.groups`, the viewer holds one of the
listed roles of that group's type, and denied otherwise. It is denied when the
decision is about no item (the `item` block is absent), and when the item is in
no group. Deny wins over the other patterns.

```json
{
  "group_role_rules": {
    "trip_day": {
      "family_note": ["trip/family", "trip/crew"],
      "private_note": ["trip/crew"]
    }
  }
}
```

One viewer who is `crew` on trip A and `family` on trip B sees `private_note`
on a day of trip A and not on a day of trip B, because each decision is made on
the item's own groups. The roles listed for a viewer follow the item access
rule: the type's anonymous floor roles, the outsider roles mapped from their
site roles, and as an active member the insider roles and the individual roles
assigned to them. A signed in person who belongs to no trip holds the same
roles an anonymous visitor does plus the outsider roles mapped from their site
roles.
