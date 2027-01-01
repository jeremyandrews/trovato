# Roles: a machine name that stays and a label people read (BG96)

A role used to have one name, and that name did two jobs. It was what an
administrator read on the roles screen, and it was the string that group rules,
upload limits, AI token budgets, per role rate limits, tile visibility and a
site's implicit roles used to find the role. The edit form renamed any role,
the built in ones included, so renaming "authenticated user" quietly stopped
every grant that named it, and nothing said so.

## The model

A role has two names.

- The **machine name** is the identity. It is lowercase letters, digits and
  underscores, at most 64 long. It is unique among the network's roles, and
  unique among each site's own roles. It is set when the role is created and
  never changes: a trigger on `roles` refuses an update that changes it,
  whatever writes the row, so the form, the CLI, config import and a plugin's
  SQL all meet the same refusal.
- The **label** is what a person reads. It is free text, unique among the
  network's roles, and the edit form changes it and nothing else.

The two built in roles keep their ids (`00000000-0000-0000-0000-000000000001`
and `...02`) and their machine names, `anonymous` and `authenticated`. Their
labels start as "anonymous user" and "authenticated user" and an administrator
may change them. Kernel code refers to them only through the constants
`ANONYMOUS_MACHINE_NAME` and `AUTHENTICATED_MACHINE_NAME` in
`models::role::well_known`.

The `system` role background work acts with (see `principals.md`) has the
machine name `system`, on the network and on each site, through the constant
`SYSTEM_MACHINE_NAME`. The database functions that seed it and grant it a
new content type find it by machine name. The network `system` role keeps
the guards it was given: it is neither deleted nor renamed.

Kubernetes and most IAM systems reference a role by a stable key and show a
display name beside it. This follows them.

## Where a role is referred to

Every one of these holds a machine name, never a label.

| Reference | Where |
| --- | --- |
| Group role mappings (`site_roles` of a group role) | `group_type.config`, `access/decide.rs` |
| Upload limits by role | `site_config` key `upload_limits`, `file/service.rs` |
| AI token budgets by role | `site_config` key `ai_token_budgets`, `services/ai_token_budget.rs` |
| Rate limits by role | `rate_limit.<bucket>.<role>` and `TROVATO_RATE_LIMIT_<BUCKET>__<ROLE>` |
| Tile visibility `roles` | `tile.visibility` |
| The roles a request's user holds | `UserContext::roles`, so a plugin's `tap` input |
| A site's implicit roles | `models/role.rs` `site_assignments` |
| Config files | `role.<id>.yml` carries `machine_name`, `label` and, since B353, `requires_second_factor`, which an import keeps as stored when the file does not say, and gives a role it makes by default (B676) |
| `trovato user role-add` and `roles` | the CLI takes and prints machine names |
| `trovato import` user files | a user's `roles` are machine names |

A role is also referred to by its row id where a foreign key is the right tool
(`user_roles`, `role_permissions`, `user_tenant_role`).

### The plugin interface

The WIT surface does not change. Where it carried role names (the `roles` of
the user a tap receives), it now carries machine names. Function names and
signatures are the same, so no plugin is rebuilt. A plugin that compared a role
name to the literal "authenticated user" must compare to `authenticated`; none
in this repository did.

A group type a plugin saves (`save-group-type`), a config file imports or the
admin form posts may still name a site role the old way. `GroupService::save_type`
stores each mapped site role as the machine name it means: `anonymous user` and
`authenticated user` become `anonymous` and `authenticated`, and any other name
that is not a machine name is folded the way the migration derived machine names
(`Site editor` becomes `site_editor`). So a caller written before machine names
keeps mapping the role it meant rather than silently mapping none, and the
request path still compares plain machine names.

## One authenticated row in the AI budget table

The AI budget page listed every role and then added a pseudo role named
"authenticated" of its own, so the table showed "authenticated user" and
"authenticated" side by side. The second column was never a role: it was a
key the budget code also read as a fallback for every signed in user. With
machine names the real role is the only column, keyed `authenticated`, and the
fallback reads the same key. The migration merges a stored "authenticated user"
entry and a stored "authenticated" entry into one, keeping the more generous
limit (`0`, unlimited, wins).

## Sites

A site's roles have machine names unique within the site. A site's two
implicit roles use the same `anonymous` and `authenticated` machine names,
scoped to the site, found by machine name, so a site renaming a label changes
nothing a visitor or account holds. A site role's storage key
(`roles.name`, `<name>@<site id>`) is unchanged and its label is `local_name`.
Renaming a site's label never touches a network role: `Role::update` writes only
rows with `tenant_id IS NULL`.

A site's owner manages these roles on the site's own host (BG145). The role
screens and the role tools act on the network's roles for a holder of
`administer users` and, on a site's own host, on that site's for a holder of
`administer site members`; the tools (`tools::role_ops`) decide who may change
what, by `people::Authority`, so a form and an MCP client meet one set of
rules. The site's writes are in `services::site_roles`, shared with `trovato
site role`, and record the security events the network's do. Refused there for
every caller: a network only permission, `administer site members` for an
implicit role, and any change to what `owner` may do, which is everything on
the site (`is_admin`, B656; `site_roles::holds_everything`). A label is checked against the site's other roles
under an advisory lock instead of a unique index, because labels that were the
same before stay.

## Migration

`20261231003401_incompatible_role_machine_names.sql` adds `machine_name`,
derives one for every role from its current label (lowercase, every run of
other characters one underscore, a numeric suffix when two collide, the older
role keeping the plain name), keeps the current name as the label, and
rewrites every stored reference in the table above. The `system` role the
principals migration seeded gets the machine name `system` before any older
role whose label slugs the same (that one gets `system_2`). It is named
`_incompatible_` because the previous release reads labels in those places; see
`UPGRADING.md`.

A network role named like a built in one (`authenticated`, `Authenticated
User`, `Anonymous`) is merged into the built in role only when it grants nothing
the built in role does not already grant, and, for the anonymous role, nothing
the authenticated role lacks (its holders are signed in, so they keep what it
gave through the authenticated role). Members are not copied: every signed in
account already holds the authenticated role, and the anonymous role's grants
are never a signed in account's. It is also kept when someone holds it and it grants anything a site may
withdraw from its own authenticated role (on a site an assigned role grants all
it holds, the built in one only the network only grants), or when a group role
is mapped from it alone (the mapping would then match every signed in or
anonymous account). Otherwise merging would give or take
permissions, so the role stays a role of its own under a suffixed machine name
and the migration says so in a notice. A stored reference to a merged role's
label is rewritten to the built in machine name, and a stored `authenticated`
key in the AI budgets (the budget page's old pseudo role) always means the built
in role; in every other reference the label `authenticated` means the role that
bears it. A per role rate limit saved under an old key goes to every role that
key named, whole label included.

A role inserted without a machine name (a plugin migration, or the previous
release during a rolling start) gets one from a trigger: its label slugged,
with a numeric suffix when taken. The trigger also gives a site's two seeded
roles the built in machine names, whichever release's seeding function wrote
them.

Before and after, over seeded users and sites, every account holds the same
permissions, which `role_machine_names_migration_test` asserts.

## Administrator

A role also carries `is_admin` (BG94): holding any role with it grants every
permission, and the network's administrators hold the role whose machine name
is `administrator`, which `20261231003800_incompatible_administrator_role.sql`
finds by that machine name and creates when it is missing. Its label is free to
change like any other. See [Design-Web-Layer.md](Design-Web-Layer.md) for the
permission rule and the last administrator guard.

## A second factor by default (B676)

`roles.requires_second_factor` (B353) is on by default for every role with
`is_admin`, every site's `owner` role and every role made after the install:
`models::role::requires_factor_by_default` is the one rule, and every way of
making a role asks it (`RoleService::create_role_requiring`, the site roles'
`insert_role_in`, the config import, the installer's `administrator_role_in`).
It is off for `authenticated`, `anonymous`, `system` and the roles a new site
is seeded with for its members (`author`, `moderator`). Giving an existing role
`is_admin` turns it on too, unless the same change says otherwise. Migration
`20270102201924_second_factor_by_default.sql` turned it on for the `is_admin`
and site `owner` roles that existed and left every other role as it was.

`roles.second_factor_by_default` says the requirement came by default: from
that migration, or because the role was made with it. Ticking it on a role
that did not have it clears the flag. `Role::second_factor_required` counts a
requirement by default only where somebody could set a factor up
(`second_factor::Here::can_set_up`: an `ENCRYPTION_KEY`, or an address where
passkeys work), so a server where nobody could set one up locks nobody out; the
status report, a message on admin pages (`helpers::add_second_factor_banner`)
and a warning at startup, naming each hosted site where it goes unasked
(`second_factor::unasked_anywhere`), say so. One ticked by hand counts
everywhere, as before. Deleting a role that requires a factor, by hand or by
default, stays an administrator's at the role's form in a browser
(`role_ops::deletable`): a role made with the box left ticked may exist only to
require one. The rule is written for people in
[admin-permissions.md](../admin-permissions.md#requiring-a-second-factor).

The test fixture turns the network `administrator` role's requirement off, and
each `own_site` owner role's, with an explicit `false`
(`common::admin_role_without_second_factor`): hundreds of tests sign in as an
administrator with a password to test something else. `second_factor_default_test`
makes its own databases and roles and sees the real default.

## Not in this change

Principals (BG95) and new permissions.
