# Admin surface permissions

Every administrative route in the kernel names the permission it requires. This
table is the whole list; it is what `crates/kernel/src/routes/` actually checks,
not a summary of intent.

Before this table existed, all but a handful of these routes called
`require_admin`, which gates on holding a role with the every permission setting
(`is_admin`, the administrator role). That is not a permission: it does not
appear in the permission grid. The practical consequence was that a role holding
a plugin's own permissions still could not use the admin UI to exercise them: a
role granted `administer argus` could not open `/admin/content/add/argus_feed`,
because that screen asked whether you were an administrator rather than whether
you could create that content.

## How the checks behave

`require_permission` (`crates/kernel/src/routes/helpers.rs`) is the single
helper every row below goes through. It:

- redirects to `/user/login` when there is no valid session, or the user is
  blocked;
- returns the user unconditionally when they hold a role with `is_admin` set
  (the `administrator` role is one), so **the administrator bypass is preserved
  on every route in this table**;
- otherwise returns the user if any of their roles grants the named permission,
  and 403 if not.

Its JSON sibling, `require_permission_json`, asks the same question and answers
in `AppError` JSON instead: **401** when nobody is signed in (or the session's
user is blocked or gone), **403** when a signed-in user lacks the permission.
`require_login` and `require_login_json` are the same pair without a permission,
and `refusal_for` gives the same 401-or-403 answer for a handler that already
holds the viewer. That is the one refusal rule: no route decides it for itself.

So for a user without the permission, every route below is exactly as strict as
it was when it called `require_admin`, and for an administrator nothing changed at
all. The only behaviour that is new is the middle case: a non-administrator role
that holds the permission now gets in.

## Content

Who may create an item of a content type is decided by `create {type} content`
alone (`create page content`), in the forms, the API, the MCP tools and a
plugin's own create. There is no general permission to create: `create content`
was dropped, and granting it is refused with a message naming the one to give.
A new content type is created by administrators alone until somebody grants its
permission, and deleting a type takes its permissions from every role that has
no type of that name left. The group permission called `create content`
([groups](groups.md)) is another thing.

The admin content screens check the same permissions the public `/item/*`
routes check, so the two ways into the same operation agree.

| Route | Method | Permission |
|---|---|---|
| `/admin/content` | GET | `edit any content` |
| `/admin/content/add` | GET | `create {type} content` for any type, or `create media`; it lists the types you may create |
| `/admin/content/add/{type}` | GET, POST | `create {type} content` |
| `/admin/content/{id}/edit` | GET, POST | `access administration pages` or `edit any content` to ask; then the item's own edit decision (`edit any content`, `edit any {type}`, `edit {type} content`, `edit own content`, `edit own {type}` or a plugin's grant) |
| `/admin/content/{id}/delete` | POST | `delete any content` |
| `/admin/content/{id}/clone` | GET, POST | `clone {type} content` (or `administer content`), plus `view` access to the source item |
| `/admin/content/bulk` | POST | `edit any content`; plus `publish content` when the action is `publish` or `unpublish`; `delete any content` when it is `delete` |

`/admin/content/add/{type}` builds its permission from the type in the path,
which is the convention `/item/add/{type}` already used, and is what makes a
plugin's content types reachable from the admin UI by a role rather than only by
an administrator. `/admin/content/bulk` is gated on the action it was asked to
perform, so a role that may publish cannot obtain a delete by routing it through
the bulk endpoint.

`/admin/content/{id}/clone` names its permission from the source item's type,
the same `clone {type} content` string the permission grid lists for every
content type (provider "Content types"), held implicitly by `administer
content` and by an administrator. Holding the permission is not enough on its own:
the route also checks the signed-in user's ordinary `view` access to the
source item, the same check `ItemService::check_access` applies anywhere else,
so a role that may clone cannot use it to read an item it could not otherwise
see.

### Publishing is its own permission

`publish content` decides whether a user may set an item's published state, and
it is checked on every item write — the admin forms, `/item/add/{type}`,
`/item/{id}/edit`, a revert, and the MCP `create_item` and `update_item` tools.
Without it:

- a create that asks to publish is refused, and a create that says nothing
  stores a draft (the model layer's default is published, so silence has to be
  answered rather than passed on);
- an update or a revert that changes the published state is refused in either
  direction, and one that leaves it alone saves normally;
- the forms render no published checkbox at all, so the ordinary case never
  produces a refusal.

It is site-wide, like `edit any content`: a per-type split
would need a permission for every type a plugin declares. A migration
(`20261004000001_grant_publish_content.sql`) grants it once to every role that
already held `create content`, `edit own content`, `edit any content` or a
per-type `create … content`, so no existing site loses the ability to publish on
upgrade. Like the admission grant above, that is a one-time correction and not a
rule: nothing makes those permissions imply this one afterwards.

### Publishing options

The item forms have a "Publishing options" section (B107). Promoted to front
page and Sticky at top of lists take `publish content` or `administer content`;
Authored by and Authored on take `administer content`. The section shows only
what the user may set, and `ItemService` checks every write again on every
path. Without the permission, a change to any of the four is refused. Asking
for the value already stored is no change. On a create, an author other than
the creator or an authored on time counts as a change. `administer content` is
granted by no migration, and an administrator holds it implicitly.

Field-level edit access is enforced on the same writes. A field a
`tap_field_access` plugin denies this user for the `edit` operation cannot be
changed by them, the forms do not render it as an input, and a submission that
leaves it out keeps the stored value rather than erasing it.

### Revisions

These routes are under `/item/*` rather than `/admin/*`, like the rest of the
revision history (`/item/{id}/revisions` and its preview and compare), but
belong in this table for the same reason the publishing permissions above do:
they are permission-gated rather than `require_admin`-gated.

| Route | Method | Permission |
|---|---|---|
| `/item/{id}/revisions/{rev}/delete` | GET, POST | `delete revisions`, and delete access to the item |

The GET is a confirm page, not an immediate delete: it checks the same two
things the POST does and answers the same way, so a user who cannot delete
never sees a form offering to. Both refuse the item's current revision with
**409**, a user who holds the permission but not delete access on this item
with **403**, and a revision that does not belong to the item (or does not
exist) with **404**. `ItemService::delete_revision` is the one path, whether
reached from this route or from `trovato item revision-delete <item>
<revision>` (`docs/cli-reference.md`), and it is never the item's current
revision: the item row points at it, and the foreign key from
`item.current_revision_id` to `item_revision.id` refuses that delete at the
database even if the service check above it did not.

`view revisions` and `delete revisions` are granted by no migration; an
administrator holds both implicitly, as every permission here.

`set item retention` lets a user set how long an item is kept: it is deleted that
many days after it was created, by cron, through the ordinary delete path (see
[data retention](deployment/data-retention.md)). It is granted by no migration;
an administrator holds it implicitly. A member's own default, set on their
account page, needs no permission.

An item in a group is decided by group permissions, not by the site
permissions above, for every operation its group type governs: a role holding
`edit any content` cannot edit a private group's content it is not a member
of. `bypass group access` exempts its holder from a group's Deny, leaving the
site rules to decide, while what a group role grants them still counts; a
migration grants it to every role holding `administer site`, and an
administrator holds it implicitly. See
[Groups](groups.md).

### Content moderation workflows

| Route | Method | Permission |
|---|---|---|
| `/admin/content/moderated` | GET | `view latest version` or `edit any content` |
| `/item/{id}/latest` | GET | view access to the item, and `view latest version` or `view revisions` |

Which states and transitions a moderated type's items move through is site
configuration (`moderation.workflows`, `docs/design/moderation-workflows.md`),
not a fixed list, so the permission that gates a move is derived rather than
fixed too: one `use <workflow id> transition <transition id>` per transition
of every workflow a site has defined, named exactly as `use editorial
transition publish` always was. These are not in `KERNEL_PERMISSIONS`, the
same way `use <format>` (above) is not: `routes::admin_user::grid_permissions`
lists one per transition, under the provider "Moderation workflows", and
`config import`'s role validation (`config_storage::yaml::known_permissions`)
accepts them the same way. `view latest version` (draft-ahead-of-published
read access and the moderated list) is the one fixed permission; it stays in
`KERNEL_PERMISSIONS` because every workflow needs it, whatever states and
transitions it defines. An administrator holds every derived permission
implicitly, like every permission here.

## Comments, files and media

| Route | Method | Permission |
|---|---|---|
| `/admin/content/comments` and its edit, status, settings and delete routes | GET, POST | `administer comments` |
| `/admin/content/files` | GET | `access files` |
| `/admin/content/files/{id}` | GET | `access files` |
| `/admin/content/files/{id}/delete` | POST | `administer files` |
| `/admin/content/media` | GET | `access media overview` |
| `/media` | GET | `access media overview`; the same list in the site's theme |
| `/admin/media` | GET | none: it only redirects to `/admin/content/media` |

### Media items

A media item (an image, a document, a video, an audio file or a remote video,
an item of kind `media`) is decided by its own rule, never by the content
permissions: `view any content` and `edit any content` do not reach it. The
`trovato_media` plugin declares the eight media permissions. On a hosted site
the `owner` role holds them all, and the `author` role
holds the four of someone who uploads: `access media overview`, `create media`,
`edit own media` and `delete own media`.

| Permission | Grants |
|---|---|
| `access media overview` | see every media item of the site, published or not (what the media library lists, and the picker will when it is built) |
| `create media` | create media items of any type |
| `edit own media` | edit the media items you uploaded |
| `edit any media` | see and edit every media item of the site |
| `delete own media` | delete the media items you uploaded |
| `delete any media` | delete any media item of the site |
| `administer media` | create media items, and see, edit and delete every media item of the site |
| `administer media types` | add and edit media types and their fields |

Without any of them, a signed in person sees the media items they uploaded,
and every viewer sees a media item that an item they may view uses, published
or not: a picture is visible wherever the post using it is.

## People

| Route | Method | Permission |
|---|---|---|
| `/admin/people`, all add, edit, cancel and delete routes, `/admin/people/{id}/unlock` and `/admin/people/{id}/second-factor/reset` | GET, POST | `administer users`; on a site's own host `administer site members`, over that site's accounts only; a non-administrator may edit, unlock, reset (the password or the second factor), block or delete only an account whose permissions they all hold, and never an administrator's |
| `/admin/people/{id}/password-reset` | POST | `administer site members`, on a site's own host only; the same accounts |
| `/admin/people/roles` and all add, edit and delete routes | GET, POST | `administer users`; on a site's own host `administer site members`, over that site's own roles only; a non-administrator may delete, and on a site rename, only a role whose permissions they all hold |
| `/admin/people/permissions` | GET, POST | `administer users`; on a site's own host `administer site members`, over that site's own roles only; a non-administrator may grant or revoke only a permission they hold |
| `/admin/users/{id}/sessions` and its revoke route | GET, POST | `administer users` |
| `/admin/recovery` | GET, POST | `administer users` |
| `/admin/people/rules`, its check box, and its add, edit and delete routes | GET, POST | `administer access rules` |

`administer access rules` is separate from `administer users` on purpose: the
rules decide who may register and sign in at all, which is a policy over every
account rather than the management of any one. No migration grants it; an
administrator holds it implicitly. A user administrator creating an account a
rule blocks is warned on `/admin/people`, not refused.

### People on a site's own host

On a hosted site's own host, `/admin/people` is the site's: it opens to a
holder of `administer site members`, which the seeded `owner` role has, and it
lists and changes the accounts of that site alone. `administer users` stays
with the network and no site role can hold it. An account of the network or of
another site answers there exactly as one that does not exist.

- The roles offered are the site's own. `anonymous` and `authenticated` are held
  by everybody, a service account's `system` role by no person, and none of the
  three is offered or accepted; a service account cannot be changed at all.
- An owner acts on every account and role of the site. Anyone else acts only on
  accounts and roles whose permissions they all hold, so never on an owner's
  account and never on the `owner` role.
- A site always keeps at least one active account with the `owner` role.
  Blocking or deleting the last one, or taking the role from it, is refused
  with the reason.
- The edit page has **Send password reset**, which mails the account the link
  the "Forgot your password?" page sends; the two share its limit of three an
  hour for one address.
- **Roles** lists the site's own roles, with their members and permissions. An
  owner adds a role, changes its label, sets what it may do and deletes it. A
  role of the network or of another site answers as one that does not exist.
- **Permissions** shows one role at a time, with a link to each of the others.
  It offers only what a site's role may hold. A permission the person looking
  does not hold is shown as it is, disabled, with the reason; a save leaves it
  alone.
- The `owner` role holds every permission of the site and is not edited, so a
  site can always be managed. `administer site members` is
  never given to `anonymous` or `authenticated`. The admin, the role tools and
  `trovato site role` all refuse these.
- `owner`, `author`, `moderator`, `anonymous`, `authenticated` and `system`
  cannot be deleted. `system` is shown and cannot be changed from the site.
- A label is at most 255 characters, holds no control character and is not
  another role's of the site. The machine name never changes.
- The every permission setting belongs to the `owner` role alone: a site's
  screens and tools neither offer nor accept it.
- Access rules, and "Who can do this?", stay the network's.

### Unlocking a sign in

Too many wrong passwords or codes lock an account for up to 15 minutes. The People list
and the account's edit page then say until when, with an **Unlock** button for
whoever may edit the account. It clears the lock for the username and the email
address, from every address, and is recorded in the audit trail as
`user.unlocked`. Setting a new password clears a lock from wrong passwords too, by
every way there is to set one. It does not clear one from wrong two-factor codes,
and nobody can unlock their own account from that one: it ends after 15 minutes, or
another administrator clears it. From a shell: `trovato user unlock <username> [--site <site>]`.

### Resetting a second factor

An account with two-factor authentication needs a code to sign in. For somebody who
lost both their phone and their recovery codes, the account's edit page has **Reset
second factor**, for whoever may edit the account. It deletes the app's key and the
recovery codes and ends the person's sessions. A checkbox, off by default, removes
their passkeys too. Afterwards the password alone signs in, so make sure who is
asking. It is recorded as `totp.removed` (and `passkey.revoked`) with the
administrator's id, and in the audit trail as `reset_second_factor`.

Nobody resets their own that way: `/user/two-factor` turns it off with a code. No API
token, MCP client or assistant can do it. From a shell, also when no administrator
can sign in: `trovato user reset-second-factor <username> [--passkeys] [--site <site>]`.

When one of the person's roles requires a second factor (below), the reset still
works and the password signs in to the pages that set up a new one, and nothing
else. If what they lost is their only passkey, tick the box that removes their
passkeys: while one that works here is left, the password is refused.

### Adding a passkey or an app asks who it is

An open session is not enough to add a way into an account. Registering a passkey at
`/user/passkeys`, setting up an app at `/user/two-factor`, making account recovery codes
and linking an external provider at `/user/linked-accounts` each ask first, in the same
step, for the proof the account gives:

| The account | What it is asked for |
|---|---|
| has an authenticator app | a code from the app, or an unused recovery code; the password is not enough |
| no app, a role requires a second factor, a passkey that works here | one of its passkeys; the password is not enough |
| no app, a password | the current password, or one of its passkeys |
| no app, no password, a passkey that works here | one of its passkeys |
| none of these (signs in through an external provider, or only has passkeys of an old domain) | a sign in less than 10 minutes ago in this browser; otherwise sign out, sign in again and come back |

The page shows the field it needs before the button is pressed. A wrong password or code
counts toward the account's sign in lock and its limit of 5 a minute, as at sign in, and
is recorded as `account.proof_refused` with the reason. A session held for a second factor
(below) is asked the same, and adds nothing to an account that got a factor meanwhile.
Somebody who has none of these and whose sign in is too old signs out and in again.

### Requiring a second factor

The role form has **Requires a second factor**, on every role but `anonymous`, the
administrator role included. "Applies the next time each person signs in. People signed in
now are not affected until then."

**Who is asked by default.** Every role with the every permission setting (the network's
`administrator`, and any other you give that setting), every hosted site's `owner` role, and
every role made from now on, whether at the form (where the box starts ticked), by an API
token, an MCP client, `trovato site role add` or a config import. Not `authenticated`, on the
network or on a site: everybody with an account holds it, so it would ask every commenter for
an app; an administrator may still tick it. Not a new site's `author` and `moderator` roles,
which are what its ordinary members get, nor `anonymous` and `system`. Giving an existing role
the every permission setting turns the requirement on with it, unless the same change turns it
off. An administrator may untick it on any role. An upgrade turns it on for the administrator
roles and site owner roles that exist and leaves every other role as it was.

It counts for every role an account holds: a network role, a hosted site's own role
on that site, and `authenticated`, which everybody signed in holds. The network's
`authenticated` holds everybody on a single site and on the network host, and nobody on
a hosted site, whose own `authenticated` role decides there.

At each sign in, by password, JSON, an external provider or account recovery, an
account with such a role:

- **with an authenticator app** is asked for its code, as always.
- **with a passkey that works on this site and no app** is refused with "This
  account signs in with its passkey.", and told its username, which a passkey sign in asks
  for, and the address where passkeys work. A passkey sign in is never held up.
- **with neither** gets a session that opens `/user/two-factor` and `/user/passkeys`
  and nothing else, until it has set up an app or registered a passkey there. A page
  leads there, anything else answers 403 `second_factor_setup_required`. Signing out
  works. An expired password is changed first. When it is done, the account's other
  sessions end, and the page with the recovery codes leads on to the page the person
  asked for when they signed in.

A JSON sign in at `POST /user/login/json` that is held answers 200 with
`required_action` and `location`, and the session it makes gets 403
`second_factor_setup_required` everywhere else. API tokens and OAuth clients are never
held.

A passkey registered under another address, such as the one before a domain move, does
not count: whoever had only that one is held, and the password alone sets up a new
factor. So have people add an app before a move. On a hosted site's own domains passkeys
work only where one is a related origin
([hosted tenancy](deployment/hosted-tenancy.md)); elsewhere it is an app or nothing. They
need `https://`, or `localhost`. When `SITE_URL` is `http://` behind a proxy that
speaks HTTPS, list the `https://` address of that same host in `WEBAUTHN_RELATED_ORIGINS`.

The last factor stays: while a role requires one, its owner cannot turn off the app or
remove the passkey that is the only one, and the page says so. Somebody with an app alone
who wants new recovery codes or has a new phone adds a passkey first, then turns the app
off and sets it up again; where passkeys do not work, an administrator resets it. An administrator's
reset, and `trovato user reset-second-factor`, still take it off.

**What a server needs.** An authenticator app needs `ENCRYPTION_KEY`. Without it people
can still register a passkey, and the role form warns. Where passkeys do not work
either, nobody could set a factor up, so nobody is locked out:

- a requirement that came by default, from the upgrade or because the role was made with
  it, holds nobody at sign in there. The status report, a message on every admin page and
  a warning in the log at startup say so. The moment a factor can be set up (the key is
  set, or the site is served where passkeys work), it holds again, at each person's next
  sign in.
- a requirement somebody ticked by hand on an existing role holds as it always did, and
  ticking it there is refused.

**Who may change it.** Only an administrator (on a hosted site, an owner) at the role's
form in a browser; anybody else sees the box and cannot change it. The same goes for
deleting a role that has it, by hand or by default, which takes the requirement away:
a role made with the box left ticked is one only an administrator deletes. No API token, MCP client or
assistant can turn it on or off, or propose to; a role one of them makes gets the default, and so
does one made by somebody who manages roles without being an administrator, so only an
administrator deletes those too.
Taking the role away from an account is still
whoever manages that account's to do. A change is recorded as
`role.changed` with `requires_second_factor_was` and `requires_second_factor_now`; for a
new role that requires one, look for `requires_second_factor_now` on its `role.created`. A config import, which
takes a shell, records neither.

**Config files** carry it as `requires_second_factor` in `role.<id>.yml`, and a value
there always wins. A file that does not say, such as one exported before the setting
existed, leaves a stored role as it is, and a role the import makes gets the default: to
turn it off by import, the file has to say `false`, and it stays off at every later import.

**If nobody can get in.** An administrator without a factor is held, not refused, and
sets one up. One who lost the only passkey:
`trovato user reset-second-factor <username> --passkeys` on the server, then the
password. If neither an app nor a passkey can be set up any more, set `ENCRYPTION_KEY`, or
turn the setting off with `trovato config export`, `requires_second_factor: false` in the
role's file, and `trovato config import`. A hosted site's own roles are not in the config
files, so there it is `ENCRYPTION_KEY`. Somebody held when no role requires a factor any
more goes on by opening `/user/two-factor`.

### Roles: machine name and label

A role has a machine name and a label. The machine name (`editor`, `club_members`)
is lowercase letters, digits and underscores, set when the role is added and
never changed; everything that refers to the role (a group role's site roles,
upload limits, AI token budgets, rate limits, tile visibility, config files,
`trovato user role-add`) uses it. The label is what the screens show, and the
edit form at `/admin/people/roles/{id}/edit` changes the label only: the
machine name is shown there as text. Leaving the machine name empty on the add
form makes one from the label. The two built in roles are `anonymous` and
`authenticated`, and their labels can be renamed like any other. See
[docs/design/roles.md](design/roles.md).

**Role membership is delegable; the permissions it can carry are not.**
The user add and edit forms carry a checkbox per role. `administer users` is a
grantable permission and roles carry permissions, so without a guard a delegated
user administrator could assign themselves a role holding permissions well
beyond their own — `administer site` and the structure screens, say — by way of
the screen they were given to manage usernames. (Since BL-33 that is an
escalation of permissions rather than a promotion to site administrator:
`administer site` is an ordinary permission and a role with the every permission
setting is given by an administrator only.) A non-administrator may therefore only grant or revoke a role whose
permissions they already hold themselves: they can hand out what they have and
no more. An administrator is unrestricted. Roles the actor may not touch are left
exactly as they were on the target rather than silently dropped.

The CLI has the same two operations without the guard, because it is not
reachable over the network and whoever runs it already has the database:
`trovato user role-add <username> <role>`, `trovato user role-remove`, and
`trovato user roles <username>` to see what someone holds. A CLI change is not
seen by a running server until its permission cache expires, which the commands
say; that is the same limitation `config import` has always had, for the same
reason.

**Administrator is a role, and it is not delegated.** There is no administrator
flag on an account. An account is an administrator by holding a role with the
"Administrator role: has every permission" setting (`is_admin`), which the
role form carries and the migration and the installer set on the role they create,
named `administrator`. `administer users` is a grantable permission, so a delegated
user administrator who could give such a role, or tick that setting, could
escalate to administrator, or revoke the real administrators and lock them out.
Only an administrator may therefore tick or untick the setting, give such a
role to anyone or take it away; for anyone else the stored value is preserved
whatever the form submitted.

**The site always keeps an administrator.** A change that would leave no active
user holding a role with the setting is refused with its reason: removing the
role from the last such user, blocking or deleting that user, deleting the last
such role, unticking the setting on it. The check runs in the service layer, so
the screens, `trovato user role-remove`, `config import` and `trovato import`
all meet it. The way back, with shell access only, is
`trovato user grant-role <username> <role>` (the same command as `role-add`)
with a role that has the every permission setting, `administrator` unless that
name was already taken by an ordinary role (see `UPGRADING.md`); no account or
id is special.

**One rule covers every screen here: a non-administrator acts only within the
permissions they hold.** The role checkboxes above were the first place it was
applied, and it applies to the rest of `/admin/people` the same way. A holder of
`administer users` who is not an administrator:

- may edit, unlock, reset the password or second factor of, block or delete an account only when every
  permission that account holds is one they hold too. A administrator's account is
  never within reach, since an administrator's authority is not a set of permissions.
  The edit form is refused with a 403 rather than shown, and so is the submit,
  before anything about the account changes, roles and password included.
- may delete a role only when every permission it carries is one they hold,
  since deleting it takes those permissions from every member.
- may grant or revoke on the permission grid only the permissions they hold.
  Any other box is left exactly as it was on every role, and the save still
  redirects back to the grid.

An administrator is unrestricted, with one exception: **the last active administrator
cannot be demoted, blocked or deleted** from these screens. A site with no active
administrator cannot be administered back into having one. Self service account
deletion has had the same guard; the edit and delete routes here now share it.

The grid also ignores, for everyone, any permission name it did not render. A
name outside `KERNEL_PERMISSIONS` and the enabled plugins' declared permissions
can only have been typed into the request, and nothing checks it.

## Taxonomy

| Route | Method | Permission |
|---|---|---|
| `/admin/structure/categories` and all its add, edit, delete and tag routes | GET, POST | `administer categories` |

`trovato_categories` also declares `create category terms`, `edit category
terms` and `delete category terms`. The tag routes could be split across those
three, and deliberately are not: they are declared by a plugin, so on a site
where that plugin is disabled they could not be granted to anyone, and the
screens would become administrator-only again through the back door.
`administer categories` is in `KERNEL_PERMISSIONS`, so it is always grantable.

### Owned vocabularies

A plugin may declare a kind of owner (a group, a club) whose vocabularies the
kernel serves under a route the plugin names, e.g. `/group/{owner}/categories`.
See "Owned vocabularies" in `docs/plugin-development.md`.

| Route | Method | Who |
|---|---|---|
| `<owner route>`, `/{vocabulary}`, `/{vocabulary}/add`, `/{vocabulary}/terms/{term}/edit` and `/delete` | GET, POST | a signed-in user the plugin's `tap_vocabulary_owner_access` grants for that owner, or a holder of the permission the plugin declares for the owner type, or an administrator |

An anonymous user is sent to sign in, and a user who is refused gets 403. A
vocabulary or term of another owner is a 404 under this owner's route. Owned
vocabularies are also listed at `/admin/structure/categories`, with their
owner, for holders of `administer categories`.

## Site structure and configuration

These screens have no more specific permission declared anywhere in the kernel
or in a shipped plugin, so they take `administer site`, which is the declared
catch-all. No parallel name was invented for them.

This is still a real change: `administer site` is a grantable permission that a
role can hold and a `role.*.yml` file can name, so a role no longer needs the
administrator property to open these screens.

| Route | Method | Permission |
|---|---|---|
| `/system/ajax`, the `add_field` trigger only | POST | what its form asks: `administer site`; on a site's own host `administer site item types`, over the types that site has (every other trigger: see below) |
| `/admin/structure/types` and its field routes, and the search switches | GET, POST | `administer site`; on a site's own host `administer site item types`, over the types that site has |
| `/admin/structure/types/{type}/search/add`, `/search/{field}/delete`, `/search/reindex`, and `/search/restore`, which goes back to the shipped search weights | GET, POST | `administer site`; on a site's own host `administer site item types`, over the types that site has and its own weights |
| `/admin/structure/types/{type}/restore`, which puts a type the site changed back as shipped | GET, POST | `administer site`; on a site's own host `administer site item types`, over the types that site has |
| `/admin/structure/types/{type}/access` | GET, POST | `administer site`; on a site's own host `administer site item types`, over the types that site has and its own roles |
| `/admin/structure/records` and its listing routes | GET | `administer site` |
| `/admin/structure/menus` and all the routes of menus, links and entries of plugins under it, and the item form's menu settings | GET, POST | `administer menus`; on a site's own host `administer site menus`, over that site's own menus only |
| `/admin/structure/stages` and all its routes | GET, POST | `administer site`; on a site's own host `administer site stages`, over that site's own stages only |
| `/admin/structure/tiles` and all its routes | GET, POST | `administer site`; on a site's own host `administer site tiles`, over that site's own tiles only |
| `/admin/structure/aliases` and all its routes | GET, POST | `administer site` |
| `/admin/gather` and all its routes, `/admin/gather/{id}/restore`, which puts a gather the site changed back as shipped, among them | GET, POST | `administer site`; on a site's own host `administer site gathers`, over the gathers that site has |
| `POST /api/v1/gather/query`, the ad hoc gather the builder preview calls | POST | `administer site` |
| `/admin/config/site` | GET, POST | `administer site`; on a site's own host `administer site settings`, over that site's own name, slogan, email address for replies, front page and `llms.txt` text only |
| `/admin/config/site/test-email` | POST | `administer site`; not found on a site's own host |
| `/admin/config/pathauto` and its regenerate route | GET, POST | `administer site` |
| `/cron/status` | GET | `administer site` |
| `/admin/config/site/maintenance`, the maintenance mode toggle | POST | `administer site`; not found on a site's own host |
| `/admin/reports/cron`, the cron report and its Run now button | GET, POST | `administer site` |
| `/admin/reports/log`, the site log | GET | `administer site` |
| `/admin/reports/audit`, the audit log | GET | `view audit log`; on a site's own host `view site audit trail`, that site's own rows only |
| `/admin/reports/tools`, the tool invocations | GET | `administer site`; on a site's own host `view site audit trail`, that site's own rows only |
| `/admin/reports/timers`, the timers report | GET | `view timers` or `administer timers` |
| `/admin/reports/timers/settings`, `/admin/reports/timers/{id}/edit` and the row actions (pause, resume, run now, cancel) | GET, POST | `administer timers` |
| `/admin/reports/mail`, the network mail log, a message, its Retry and Cancel | GET, POST | `administer site` |
| `/admin/reports/mail/suppressions`, the suppressed addresses, Remove and add | GET, POST | `administer site` |
| `/admin/mail`, a site's own mail log | GET | `view own site mail` and an active `user_tenant` membership of the site |
| `/admin/reports/page-not-found`, the 404 log's report | GET | `access site reports` or `administer site` |
| `/admin/reports/page-not-found/settings` | GET, POST | `administer site` |

While maintenance mode is on, a signed-in user without `bypass maintenance mode`
gets the maintenance page like an anonymous visitor. Administrators hold it
implicitly; grant it to a role whose members must keep working during the window.

While the `trovato_redirects` plugin is enabled, a row on the 404 log's report
offers a "Create redirect" link to whoever also holds `administer redirects`;
the link is just a prefilled `/admin/config/redirects/add`, so it checks
nothing of its own.

## Who can see each field

Each content type has a Field access tab (`/admin/structure/types/{type}/access`, `administer site`; on a site's own host `administer site item types`, for the types that site has). It lists every field of the type twice, once for who may see it and once for who may change it. On a site's own host the columns are that site's own roles, without `owner`, which always sees and changes every field, and `system`, which is read only; a row with no role ticked is for owners alone there. A type the main site wrote or one of another site is not found.

A field operation is either open or limited:

- **Open** is the default: anyone who can see the item can see the field, and anyone who can change the item can change it. Tick "Anyone who can see the item" to leave a row open. A ticked "Anyone" wins over any role ticked in the same row.
- **Limited** means only the roles ticked in that row, and administrators, who always can. Untick "Anyone" and tick the roles. A row with no role ticked is for administrators alone.

A role that may change a field must also be able to see it, so a save that ticks "change" for a role without "see" is refused with an error on that row. Changing a field cannot be left open to anyone while seeing it is limited, for the same reason. An editor who is not an administrator can choose roles only for the access they hold themselves; other rows are refused.

A limit is stored with the field, so it travels with the content type when the site's configuration is exported. Who passes it is a permission on each role, `view field <type> <field>` or `edit field <type> <field>`. Those permissions appear on the permission grid under "Field access", only for fields that are limited, and a role's grants export with the role. Deleting a field, or a content type, takes its permissions from every role it concerned: for a site's own type that site's roles, for a network type every role but those of a site with a type of its own by that name.

A limited field is withheld from everyone without the grant on every path that reads it (the item page, the edit form, the JSON API, the MCP tools, Gather listings, feeds, site search and the search index), and a save that changes it is refused. A field limited to see is left out of the search index, so no word in it finds the item. On a site's own host a long text field named `body` or `field_body` that is limited to see on one of the site's own types is left out of the search itself: such an item is found by its title alone. Any plugin that answers `tap_field_access` still votes on every field and deny wins.

Of a comment type the screen lists the fields the type adds, and no others. The body of a comment, like its subject, is for everybody who may read the comment.

In a person's own [data export](user-data-export.md), a comment they wrote has the added fields they may see, by their roles on the comment's site: a field limited to others is left out, also when a moderator filled it in, and so is what is kept from a field that was deleted. Their content has every field stored with it, limited ones too.

Rules by role inside a group are not on this screen yet.

## Redirects

| Route | Method | Permission |
|---|---|---|
| `/admin/config/redirects` | GET | `view redirects` |
| `/admin/config/redirects/add`, `/{id}/edit` and `/{id}/delete` | GET, POST | `administer redirects` |

Both are declared by `trovato_redirects`, so neither is grantable on a site
where that plugin is disabled (the routes themselves 404 there too). The JSON
API mirrors this: `GET /api/v1/redirects` and `GET /api/v1/redirect/{id}` take
`view redirects`; `POST /api/v1/redirect`, `PUT /api/v1/redirect/{id}` and
`DELETE /api/v1/redirect/{id}` take `administer redirects` and the
`X-CSRF-Token` header.

## Image styles

| Route | Method | Permission |
|---|---|---|
| `/admin/config/image-styles`, the styles and image sets | GET | `administer image styles` |
| `/admin/config/image-styles/add`, `/{name}/edit` and `/{name}/delete` | GET, POST | `administer image styles` |
| `/admin/config/image-styles/sets/add`, `/sets/{name}/edit` and `/sets/{name}/delete` | GET, POST | `administer image styles` |
| `/admin/config/image-styles/preview`, the live preview of a style | GET | `administer image styles` |

The permission is declared by `trovato_image_styles`, so it is not grantable on
a site where that plugin is disabled, where the routes 404 too (B478h). Every
write checks the form's CSRF token. The preview draws the newest image the
viewer may be served, so it shows nothing the viewer could not fetch.

## Appearance

| Route | Method | Permission |
|---|---|---|
| `/admin/appearance` and a theme's screenshot | GET, POST | `administer themes` |
| `/admin/appearance/images` | POST | `administer themes`, or the site's owner |

The default theme draws every page outside `/admin`, the administration theme
every page under it. No migration grants `administer themes`; an administrator
holds it implicitly.

## Text formats

| Route | Method | Permission |
|---|---|---|
| `/admin/config/formats` and its add, edit and delete routes | GET, POST | `administer text formats` |

Who may use a format is the `use <format>` permission, as it always was for
`filtered_html` and `full_html`; a format the site adds gets its own, and the
permission grid lists it. The format's edit form ticks roles for that
permission. A non-administrator may change it only for a format whose permission
they hold themselves, the grid's rule; otherwise the role boxes are shown
disabled and the save leaves the grants as they were. `plain_text` needs no
permission. A name that would make the permission one of the kernel's (`ai`,
`stages`) cannot be given to a new format. The three built-in formats cannot be deleted and their filter
cannot be changed.

## AI

| Route | Method | Permission |
|---|---|---|
| The AI provider, budget, chat and assistant screens, and AI on and off (`/admin/system/ai`) | GET, POST | `configure ai`, and `view ai usage` for usage reporting |

On a hosted site's own host these screens show and change that site's AI alone:
its providers and keys, budgets, chat, assistant and switch. `use ai`,
`configure ai` and `view ai usage` are permissions of the site's own roles
there. The site's administrators hold them, everybody else once the owner ticks
them on the site's Permissions page, and no grant of the network's roles reaches
a site. `use ai` lets a role spend the site's key; the chat, the writing
assistant and the AI Assistant also ask for their own permission.

## Translation

| Route | Method | Permission |
|---|---|---|
| `/admin/content/{id}/translate` | GET | content: `translate content` and view access; media, a tile or a menu link: edit access to it, and `translate content` opens none |
| `/admin/content/{id}/translate/{lang}` | GET, POST | as above |
| `/admin/content/{id}/translate/{lang}/delete` | POST | as above |
| `/admin/content/{id}/translate/{lang}/revisions` | GET | whoever may translate the item: edit access, or for content `translate content` and view access |
| `/admin/content/{id}/translate/{lang}/revisions/compare` | GET | as above |
| `/admin/content/{id}/translate/{lang}/revisions/{rev_id}` | GET | as above |
| `/admin/content/{id}/translate/{lang}/revert/{rev_id}` | POST | as above |
| `/admin/content/{id}/translate/{lang}/delete-for-good` | GET, POST | delete access to the item |

## Search

`/search` and `/api/v1/search` need `search content` and `access content`.

Server search covers Live and, for a `use stages` holder, the stage they
switched to. It skips a stage whose Visibility is Internal, the default for a
new stage. On the stages it covers, a visitor finds:

- every published item (a plugin cannot refuse one to a visitor with
  `access content`);
- their own unpublished items, if they are signed in and hold
  `view own unpublished content`, `view own content` or `view any content`.

If a plugin denies an author their own unpublished item, the page hides it but
the total counts it.

An administrator holds both search permissions implicitly and skips every
visibility rule: they find every item, published or not, on Live and on the stage
they switched to, even an Internal one.

No one else finds or counts another author's unpublished item, even with
`view any content`, nor an unpublished item, their own included, that only a
type-specific permission or a plugin opens.

When the `trovato_search` plugin is enabled and its Pagefind index has been
built, the browser loads that index and `/search` lists its results instead,
for every visitor allowed to search: the published Live items `anonymous user`
could view when each was last indexed. Taking `access content` from that role
empties the index only after `trovato search rebuild` and the next cron run.

## Administrator only

Two routes keep `require_admin` and are not delegable by permission, because
they change who holds privilege rather than exercising it. Enabling a plugin
runs that plugin's code in the kernel and can introduce new permissions, new
routes and new tables, so it is not something a permission should be able to
grant.

| Route | Method | Check |
|---|---|---|
| `/admin/plugins` | GET | `require_admin` |
| `/admin/plugins/toggle` | POST | `require_admin` |

Site installation is also administrator-territory, but it runs before any user
exists and is gated by the installer rather than by a route check, so it does
not appear here.

## Admission to the section

`/admin` takes `access administration pages`, which is admission to the
administration section and nothing more. It is the weakest permission in
`KERNEL_PERMISSIONS` by design: every screen listed above still asks for its
own, so this one opens the door and confers no authority inside it.

It exists because the conversion above left a gap at the front door. Every
screen became delegable and the dashboard did not, so a role granted only
`administer comments` could reach `/admin/content/comments` by typing the
address and got 403 on the page that would have linked to it.

| Route | Method | Permission |
|---|---|---|
| `/admin` | GET | `access administration pages` |

Nothing implies it and it implies nothing. The single exception is a one-time
migration that grants it to every role already holding `administer site`, so an
upgrading site does not lose its dashboard; `administer site` does not imply it
afterwards, and a role granted `administer site` from now on gets exactly that.
A delegated role needs this permission added before it can use the dashboard,
which is new capability rather than a regression — see
[UPGRADING.md](../UPGRADING.md).

The dashboard's own cards are filtered to what the viewer may open: the
structure card needs `administer site`, and each "Add *type*" link needs the
same `create {type} content` string `/item/add/{type}` checks. The page
therefore never offers a door that answers 403.

The update banner, which names the running version and whether a security
release is outstanding, stays on `administer site` rather than following the
page. Someone admitted to moderate comments cannot act on an update, so opening
the section wider does not widen that disclosure.

The admin layout's sidebar is filtered the same way (BL-117, B71 Part 6). It
is built from one table, `routes::admin_nav::LINKS`, which names each screen
and the permission its page asks for, so a delegated role sees only the links
it may open.

`/system/ajax` no longer asks for `administer site` (B71 Part 4). It serves the
AJAX callbacks of every form built by the form pipeline, so it checks the
form's own access instead:
- a valid `X-CSRF-Token`;
- form state built for the caller;
- whether the caller may still open that form (edit access on the item, or the
  create permission for the type).

One trigger has a rule of its own: `add_field`, the "Add field" button of a
content type's field list. It asks what posting that form asks: `administer
site`, and on a site's own host `administer site item types`. It answers in
JSON, in this order:
- 401 when nobody is signed in;
- 403 without the permission;
- 403 without a valid `X-CSRF-Token`;
- the form expired message without form state built for the caller;
- on a site's own host, 404 when the form's type is not one of that site's own,
  in the same words whether or not the type exists.

See `docs/plugin-development.md`.

## Permissions every content type has

Every content type has these permissions, whether a plugin, a config import or
the admin UI made it: `view {type} content`, `create {type} content`, `edit
{type} content`, `delete {type} content`, `view own {type}`, `edit own {type}`,
`delete own {type}` and `clone {type} content`. The kernel derives them from the
type name (`content::type_permissions`), so a role file in the same import that
adds the type may grant them, the permission grid lists them, and a hosted
site's own types get them for the site's roles. The grid shows a name under
"Content types" unless a plugin declares the same name, which keeps its own
provider and description; the set is the union. A type named `any`, `own` or
`content` does not derive `{op} any content` or `{op} own content`, because
those names are the site wide grants.

## The `system` and `deleted user` accounts

Two accounts exist on every install, and on every site, that nobody signs in as.
The people list marks them as service accounts and they cannot be deleted.

- **`system`** is who cron, the queue worker, plugin background calls and the
  command line act as. It holds the `system` role and nothing else: being
  background grants no access. To change what background work may do, edit the
  `system` role at `/admin/people/permissions` like any other role. A job that
  starts failing with "access denied" after you removed a grant needs that grant
  back. `trovato <command> --as <user>` runs a command as a named person with
  exactly their access instead.
- **`deleted user`** owns the content kept from deleted accounts (items,
  revisions, comments, files), so deleting an account never takes the writing
  with it and never assigns it to the anonymous visitor.

Both accounts are protected in the user model, which every path goes through
(the admin screens, the command line and the API), so none can get around it:

- Neither can be deleted or cancelled.
- Neither can be unblocked, given a password, or have its service account
  marker cleared.
- The `system` role cannot be removed from the `system` account, renamed or
  deleted. A site's `system` role is changed with `trovato site role` only: the
  site's own admin and tools show it and refuse to change it. It cannot be
  deleted and is never assigned to a person.

The people list shows no delete or block control for them, and an edit attempt
shows the refusal. The `system` role's grants stay editable like any role's.

Background work is held to everything a person is: item access, group rules
(the role holds `bypass group access` by default), the field rules a field
access plugin applies (grant the plugin's field permission to the `system` role
for a job that reads or writes such a field), file access for document
conversion, and retention (an expired item or revision on a site is deleted
only when that site's `system` role holds `delete any content` or
`delete revisions`). A grant change reaches running background work at once:
the permission cache and the cached `system` principal are cleared together.

### Upgrading

The upgrade creates both accounts per site and moves every row that
was authored by the old nil id: items with no revision (written by configuration
import) to `system`, everything else to `deleted user`. The `system` role starts
with exactly what background work needed before, so cron, the queue and plugin
jobs keep working. If you restricted access in a way that relied on background
work being unrestricted, grant it to the `system` role explicitly. In
particular, a field access plugin's governed fields are now decided for
background work too: grant the plugin's permissions to the `system` role if a
scheduled job writes them.

The upgrade stops, and changes nothing, if a person holds a role named
`system` on the network or on a site: that role would otherwise gain what
background work needs. Rename the role (or take it from those people) and run
it again. If a person already has the name `system` or `deleted user`, the
account is named `system (service)` (or `(service 2)`, and so on) instead.
