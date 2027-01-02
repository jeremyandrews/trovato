# Tool coverage of the admin

Status: B419h; the pending list and the recipe, B624a. The reference for
tools is [tools.md](tools.md).

Every state changing handler outside `/api/` (every non GET route in
`crates/kernel/src/routes/` and `main.rs`, and one row for the plugin page
routes) is listed below with its domain and the tool that performs it. The
table is generated: `tests/tools_coverage_test.rs` reads the route
declarations, fails when this table is stale, and rewrites it with

```sh
UPDATE_TOOLS_COVERAGE=1 cargo test -p trovato-kernel --test tools_coverage_test
```

## The rule

An HTML form handler parses the form, calls `tools::invoke` with channel
`form` (the audit word for the HTML forms) in `execute` mode as the signed in
person, and renders the result or the typed error. It holds no write of its
own. A page that only renders may call services directly.

The guard fails on a state changing handler that

- does not reach `tools::invoke` (or the `web_tool` helper over it) from its own
  file, unless it is on `ROUTES_ALLOWED` in
  `crates/kernel/src/tools/surface_allowlist.rs`, one line of reason each (sign
  in, sign out, password reset, WebAuthn ceremonies, the installer, OAuth
  endpoints, session plumbing, machine triggers), and is not one of the
  handlers from before the rule, each a line of
  `crates/kernel/tests/tools_coverage_pending.txt`.

The pending list only loses lines:

- a handler that is pending and not on the list fails the guard, and its
  message points here, to [Adding an admin write](#adding-an-admin-write);
- a line whose handler is on the invoker now, allowlisted, renamed or gone fails
  the guard until it is deleted (`UPDATE_TOOLS_COVERAGE=1` deletes it; it never
  adds one);
- `ci-check-pending-list` (`crates/ci-tools`, run in CI's Format job and in
  `./scripts/pre-commit-check.sh`) fails a change whose list holds a line the
  base commit's list does not have.

A line is `METHOD path file::handler`, one handler per line, sorted by path and
then method, with no count anywhere, so two changes that each delete a
different line merge without a conflict unless the two lines are adjacent.

A covered handler also names no direct item write (`items().update(` and the
like): the write is the tool's.

Growing the pending list is never in scope for a feature change, whatever
the domain order below says about when the rest of a domain moves. A reviewer
finding that a change adds a pending handler, or works around the guard, is
always accepted: the change puts its handler on the invoker instead.

## Adding an admin write

Do this before writing the handler. A new state changing admin handler goes on
the invoker even when the rest of its domain has not moved yet: one tool for
just that action, registered beside the domain's future tools, called from the
handler. Nothing else in the domain has to move.

The worked example is the Field access save, `POST
/admin/structure/types/{type}/access`: the tool `field_access_set` in
`crates/kernel/src/tools/content_type_ops.rs`, the handler
`admin_field_access::save` in `crates/kernel/src/routes/admin_field_access.rs`,
and the test `the_tool_and_the_screen_store_the_same_rules` in
`crates/kernel/tests/field_access_screen_test.rs`.

1. **The domain's tools file.** Tools live in `crates/kernel/src/tools/`, one
   file per domain of the [domain order](#domain-order): `item_ops.rs` for
   items, `content_type_ops.rs` for content types and fields. When the domain
   has no file yet, make one with a `//!` doc naming its domain, a
   `register(registry)` function, a `mod` line in `tools/mod.rs` and one call
   in `builtin::register_all`.
2. **The tool.** An input type (`Deserialize + JsonSchema`, a `///` on every
   field: they are the schema an agent reads), an output type
   (`Serialize + JsonSchema`), and `Tool::new` with a name, a title, one
   description sentence, the `Effect`, the permission the screen takes, and the
   handler: the checks and the write, through the services, as `ctx.user`.
   Every write carries `with_describe`, what it would do in one sentence. A
   minimal tool is about forty lines:

   ```rust
   #[derive(Debug, Deserialize, JsonSchema)]
   struct ThingSaveInput {
       /// The thing's machine name.
       name: String,
   }

   #[derive(Debug, Serialize, JsonSchema)]
   struct ThingSaveOutput {
       /// The thing saved.
       name: String,
   }

   fn thing_save() -> Tool {
       Tool::new(
           "thing_save",
           "Save a thing",
           "Save a thing's settings.",
           Effect::Write,
           "administer site",
           |ctx: ToolContext, input: ThingSaveInput| async move {
               // The rules and the write, through the services, as ctx.user.
               Ok(ThingSaveOutput { name: input.name })
           },
       )
       .with_describe(|_ctx: ToolContext, input: ThingSaveInput| async move {
           Ok(Description {
               summary: format!("Save the thing {}.", input.name),
               details: serde_json::json!({ "name": input.name }),
           })
       })
   }
   ```

3. **The handler.** It keeps the page's permission check and the form pipeline
   check (CSRF), turns the posted form into the tool's input, and calls
   `super::web_tool::run(&state, user.id, "thing_save", input)`. `Ok` is the
   redirect and the flash message; `ToolError::InvalidInput` is the form again
   with the message; anything else is `web_tool::refusal` (or
   `web_tool::failure` for an internal error). When the screen shows each
   problem at its own box, put the check in one function the tool calls and the
   handler calls first, as `content_type_ops::access_problems` is, so the two
   cannot disagree.
4. **The registry and the docs.** Add the name to
   `the_kernel_registers_every_operation` in
   `crates/kernel/tests/tools_registry_test.rs` and a row to "The registered
   tools" in [tools.md](tools.md).
5. **One parity test.** The screen and the tool, given the same change, store
   the same result.
6. **The table.** `UPDATE_TOOLS_COVERAGE=1 cargo test -p trovato-kernel --test
   tools_coverage_test` rewrites the table below with the handler's tool.

## Why pending grew

Until B624a the pending set was a number, `PENDING_MAX` in the test, and twelve
handlers were added to it after the guard landed: `admin_site_plugins::turn_on`
and `turn_off`, `plugin_admin::plugin_settings_submit`, six `admin_webhook`
writes, `admin_customise::customise_submit` and `use_theme`, and
`admin_field_access::save`. The causes, each with its evidence and its fix:

1. **The guard enforced a count that any change could raise.** The failure
   said "pending grew to N (the checked in count is M)", naming the one line to
   edit, and every raise was that line and a comment: `41f3d0ca` (#602, the
   guard's own branch, lowered to 137 after merging `main` and then raised back
   to 139 for the two plugin handlers `main` had gained), `e534df0f` (#471,
   140), `dfd29b72` (#662, 146), `b0d1caef` (#679, 148), `0943bc88` (#570,
   149). The unmerged `d07c6245` (B478h) raised it again, to 154. Fixed: the
   count is gone; the set is a list that only loses lines, its failure message
   names no number, and `ci-check-pending-list` refuses an added line.
2. **The words said "only goes down" and the test allowed up.** The constant's
   doc and this file said the number only shrinks and that "a new handler that
   is not on the invoker fails"; neither was true once the number moved. Fixed:
   the guard is the list, and what this file says is what the guard checks.
3. **No path existed for one new write in a domain that had not moved.** The
   only admin handlers on the invoker were the items domain's (the other
   tools, such as `search_query`, `content_type_list`, the category and stage
   tools, were not written for one admin form's write), this file presented
   the move as "one prompt each" per domain, and nothing said how small a
   single tool is. The run that made #662 (B93b) answered its reviewer that
   "moving them onto the tool invoker is a separate domain job" (its run
   report; the pull request carries no review comments). Fixed: [Adding an admin write](#adding-an-admin-write),
   with `field_access_set` converted as the example.
4. **Precedent did the deciding.** Each raise left a comment beside the
   constant, and the comment log became the template: "beside the redirect
   admin forms they are modelled on" (`dfd29b72`, and again in `d07c6245`),
   "beside the other `admin_content_type` screen writes that are pending"
   (`0943bc88`), and one run's report defends its raise as made "as an
   earlier pending increase did". A new screen is modelled on its neighbours,
   and its neighbours were pending. Fixed: the log is deleted, and the recipe
   gives a neighbour that is on the invoker.
5. **An agent met the rule only after writing the handler.** `AGENTS.md`,
   `CONTRIBUTING.md` and the kernel skill did not mention `tools::invoke`; the
   first word of the rule was the failing test, when the cheapest fix was the
   number. Fixed: the rule and the recipe are in `AGENTS.md` ("Adding a route
   or an admin screen"), in the guard's doc comment and in its failure message.
6. **A review finding against a raise could be declined.** The B93b review
   flagged the 140 to 146 raise as weakening the guard and the run rejected the
   finding because "earlier handlers raised PENDING_MAX the same way with a
   comment" (#662's run report). Fixed: the paragraph above "Adding an admin
   write" says growing pending is never in scope and such a finding is always
   accepted.
7. **The number made concurrent changes conflict, and resolving them made
   raising routine.** Every raise edited the same line, so two open changes
   that each added a handler conflicted there, and the resolution was to
   re-add the numbers (#602's "Lower PENDING_MAX to 137 ... after merging
   main" and the raise that followed). Fixed: one line per handler, no total,
   so deletions merge unless adjacent and there is no number to resolve.

## Domain order

The domains move onto the invoker in this order, one prompt each:

1. items
2. content types and fields
3. categories, tags, menus, aliases, redirects
4. comments
5. users, roles, permissions, tokens, OAuth clients (never readable secrets)
6. files and media
7. gather, text formats, languages and translations
8. stage, workflow, configuration, appearance
9. search, queue, timers, plugins (enable and disable as destructive)

The last group, `sign in, installer and plumbing`, is the allowlist.

## The table

<!-- BEGIN GENERATED: tools coverage -->

| Domain | Method | Path | Handler | Tool |
| --- | --- | --- | --- | --- |
| items | POST | `/admin/content/add/{type}` | `admin_content::add_content_submit` | `item_create` |
| items | POST | `/admin/content/bulk` | `admin_content::bulk_content_action` | `item_bulk` |
| items | POST | `/admin/content/media/add/{type}` | `admin_content::add_media_submit` | `item_create` |
| items | POST | `/admin/content/media/bulk` | `media_admin::bulk_confirm` | allowlisted: media bulk delete confirmation: shows the ticked rows and who uses them; the delete is the next post, through media_delete |
| items | POST | `/admin/content/media/bulk/delete` | `media_admin::bulk_delete` | `media_delete` |
| items | POST | `/admin/content/media/{id}/delete` | `media_admin::delete_media` | `media_delete` |
| items | POST | `/admin/content/media/{id}/edit` | `admin_content::edit_media_submit` | `item_update` |
| items | POST | `/admin/content/stages/{stage}/confirm` | `admin_stage_publish::confirm_page` | allowlisted: the confirm step of a stage publish: reads the review again and saves nothing; the publish it leads to goes through stage_publish |
| items | POST | `/admin/content/stages/{stage}/discard/{key}` | `admin_stage_publish::discard_submit` | `stage_discard` |
| items | POST | `/admin/content/stages/{stage}/publish` | `admin_stage_publish::publish` | `stage_publish` |
| items | POST | `/admin/content/stages/{stage}/publishes/{id}/undo` | `admin_stage_publish::undo_submit` | `undo_stage_publish` |
| items | POST | `/admin/content/{id}/clone` | `admin_content::clone_content_submit` | `item_clone` |
| items | POST | `/admin/content/{id}/delete` | `admin_content::delete_content` | `item_delete` |
| items | POST | `/admin/content/{id}/edit` | `admin_content::edit_content_submit` | `item_update` |
| items | POST | `/item/add/{type}` | `item::create_item` | `item_create` |
| items | POST | `/item/{id}/delete` | `item::delete_item` | `item_delete` |
| items | POST | `/item/{id}/edit` | `item::update_item` | `item_update` |
| items | POST | `/item/{id}/revert/{rev_id}` | `item::revert_revision` | `item_revert` |
| items | POST | `/item/{id}/revisions/{rev_id}/delete` | `item::delete_revision` | `item_revision_delete` |
| content types and fields | POST | `/admin/structure/types/add` | `admin_content_type::add_content_type_submit` | pending |
| content types and fields | POST | `/admin/structure/types/{type}/access` | `admin_field_access::save` | `field_access_set` |
| content types and fields | POST | `/admin/structure/types/{type}/edit` | `admin_content_type::edit_content_type_submit` | pending |
| content types and fields | POST | `/admin/structure/types/{type}/fields/add` | `admin_content_type::add_field` | pending |
| content types and fields | POST | `/admin/structure/types/{type}/fields/{field}/delete` | `admin_content_type::delete_field_submit` | pending |
| content types and fields | POST | `/admin/structure/types/{type}/fields/{field}/edit` | `admin_content_type::edit_field_submit` | pending |
| content types and fields | POST | `/admin/structure/types/{type}/restore` | `admin_content_type::restore_type_submit` | `content_type_restore` |
| content types and fields | POST | `/admin/structure/types/{type}/search` | `admin_content_type::save_search_switches` | pending |
| content types and fields | POST | `/admin/structure/types/{type}/search/add` | `admin_content_type::add_search_config` | pending |
| content types and fields | POST | `/admin/structure/types/{type}/search/reindex` | `admin_content_type::reindex_content_type` | pending |
| content types and fields | POST | `/admin/structure/types/{type}/search/restore` | `admin_content_type::restore_search_weights_submit` | `search_weights_restore` |
| content types and fields | POST | `/admin/structure/types/{type}/search/{field}/delete` | `admin_content_type::remove_search_config` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/config/pathauto` | `admin_pathauto::save_pathauto_config` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/config/pathauto/regenerate` | `admin_pathauto::regenerate_aliases` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/config/redirects/add` | `admin_redirect::add_redirect_submit` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/config/redirects/{id}/delete` | `admin_redirect::delete_redirect` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/config/redirects/{id}/edit` | `admin_redirect::edit_redirect_submit` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/aliases/add` | `admin_alias::add_alias_submit` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/aliases/{id}/delete` | `admin_alias::delete_alias` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/aliases/{id}/edit` | `admin_alias::edit_alias_submit` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/categories/add` | `admin_taxonomy::add_category_submit` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/categories/{id}/delete` | `admin_taxonomy::delete_category` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/categories/{id}/edit` | `admin_taxonomy::edit_category_submit` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/categories/{id}/tags/add` | `admin_taxonomy::add_tag_submit` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/menus/add` | `admin_menu::add_menu_submit` | `menu_create`, `menu_update` |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/menus/{menu}/add` | `admin_menu::add_link_submit` | `menu_link_create`, `menu_link_update` |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/menus/{menu}/delete` | `admin_menu::delete_menu` | `menu_delete` |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/menus/{menu}/edit` | `admin_menu::edit_menu_submit` | `menu_create`, `menu_update` |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/menus/{menu}/override` | `admin_menu::override_submit` | `menu_override_set` |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/menus/{menu}/{id}/delete` | `admin_menu::delete_link` | `menu_link_delete` |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/menus/{menu}/{id}/edit` | `admin_menu::edit_link_submit` | `menu_link_create`, `menu_link_update` |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/tags/{id}/delete` | `admin_taxonomy::delete_tag` | pending |
| categories, tags, menus, aliases, redirects | POST | `/admin/structure/tags/{id}/edit` | `admin_taxonomy::edit_tag_submit` | pending |
| categories, tags, menus, aliases, redirects | POST | `{base}/{vocabulary}/add` | `owned_vocabulary::add_submit` | pending |
| categories, tags, menus, aliases, redirects | POST | `{base}/{vocabulary}/terms/{term}/delete` | `owned_vocabulary::delete` | pending |
| categories, tags, menus, aliases, redirects | POST | `{base}/{vocabulary}/terms/{term}/edit` | `owned_vocabulary::edit_submit` | pending |
| comments | POST | `/admin/content/comments/settings` | `admin::save_comment_settings` | pending |
| comments | POST | `/admin/content/comments/{id}/approve` | `admin::approve_comment` | pending |
| comments | POST | `/admin/content/comments/{id}/delete` | `admin::delete_comment_admin` | pending |
| comments | POST | `/admin/content/comments/{id}/edit` | `admin::edit_comment_submit` | pending |
| comments | POST | `/admin/content/comments/{id}/spam` | `admin::mark_comment_spam` | pending |
| comments | POST | `/admin/content/comments/{id}/unpublish` | `admin::unpublish_comment` | pending |
| comments | POST | `/comment/{id}/delete` | `comment::delete_submit` | pending |
| comments | POST | `/comment/{id}/edit` | `comment::edit_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/config/people/security` | `admin_security::security_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/add` | `admin_user::add_user_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/permissions` | `admin_user::save_permissions` | `role_permissions_set` |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/roles/add` | `admin_user::add_role_submit` | `role_create` |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/roles/{id}/delete` | `admin_user::delete_role` | `role_delete` |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/roles/{id}/edit` | `admin_user::edit_role_submit` | `role_update` |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/rules/add` | `admin_access_rules::add_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/rules/check` | `admin_access_rules::check_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/rules/{id}/delete` | `admin_access_rules::delete_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/rules/{id}/edit` | `admin_access_rules::edit_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/{id}/cancel` | `admin_user::cancel_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/{id}/delete` | `admin_user::delete_user` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/{id}/edit` | `admin_user::edit_user_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/{id}/password-reset` | `admin_user::send_password_reset` | `user_password_reset_send` |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/{id}/second-factor/reset` | `admin_user::reset_second_factor` | `user_second_factor_reset` |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/people/{id}/unlock` | `admin_user::unlock_user` | `user_unlock` |
| users, roles, permissions, tokens, OAuth clients | POST | `/admin/users/{user_id}/sessions/{device_id}/revoke` | `sessions::admin_revoke_session` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/connected-apps` | `oauth_pages::disconnect` | `oauth_consent_revoke` |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/data-export` | `user_data_export::request` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/delete/confirm` | `user_delete::delete_confirm_submit` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/delete/passkey/finish` | `user_delete::passkey_finish` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/delete/passkey/start` | `user_delete::passkey_start` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/delete/reauth` | `user_delete::delete_reauth` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/linked-accounts` | `linked_accounts::change` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/mail/resubscribe` | `mail_preference::resubscribe` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/mail/unsubscribe/{token}` | `mail_preference::unsubscribe` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/passkeys/{id}/rename` | `webauthn::rename_credential` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/passkeys/{id}/revoke` | `webauthn::revoke_credential` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/password` | `auth::password_change` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/password/remove` | `webauthn::remove_password` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/profile` | `auth::profile_update` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/recovery-codes/generate` | `recovery::generate_recovery_codes` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/sessions/revoke-others` | `sessions::revoke_other_sessions` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/sessions/{device_id}/rename` | `sessions::rename_session` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/sessions/{device_id}/revoke` | `sessions::revoke_session` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/tokens` | `api_token::create_token_form` | pending |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/two-factor/confirm` | `two_factor::confirm` | allowlisted: a person's own second factor: proved by a code from their app and answered with recovery codes, which no tool may take, return or record |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/two-factor/remove` | `two_factor::remove` | allowlisted: a person's own second factor: only a current code or a recovery code removes it, which no tool may take or record |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/two-factor/setup` | `two_factor::setup` | allowlisted: a person's own second factor: a tool is what a token or an assistant can call, and neither may handle the secret this answers with |
| users, roles, permissions, tokens, OAuth clients | POST | `/user/{id}/cancel` | `admin_user::cancel_submit` | pending |
| files and media | POST | `/admin/config/media` | `admin_config::media_config_submit` | pending |
| files and media | POST | `/admin/content/files/{id}/delete` | `admin::delete_file` | pending |
| files and media | POST | `/file/upload` | `file::upload_file` | pending |
| gather, text formats, languages and translations | POST | `/admin/config/formats/add` | `admin_text_format::add_submit` | pending |
| gather, text formats, languages and translations | POST | `/admin/config/formats/{format}/delete` | `admin_text_format::delete_submit` | pending |
| gather, text formats, languages and translations | POST | `/admin/config/formats/{format}/edit` | `admin_text_format::edit_submit` | pending |
| gather, text formats, languages and translations | POST | `/admin/config/languages` | `admin_language::save_settings` | pending |
| gather, text formats, languages and translations | POST | `/admin/config/languages/add` | `admin_language::add_submit` | pending |
| gather, text formats, languages and translations | POST | `/admin/config/languages/{code}/delete` | `admin_language::delete_submit` | pending |
| gather, text formats, languages and translations | POST | `/admin/config/languages/{code}/edit` | `admin_language::edit_submit` | pending |
| gather, text formats, languages and translations | POST | `/admin/content/{id}/translate/{lang}` | `admin_translation::translation_save` | `item_translation_save` |
| gather, text formats, languages and translations | POST | `/admin/content/{id}/translate/{lang}/delete` | `admin_translation::translation_delete` | `item_translation_remove` |
| gather, text formats, languages and translations | POST | `/admin/content/{id}/translate/{lang}/delete-for-good` | `admin_translation::delete_for_good` | `item_translation_delete` |
| gather, text formats, languages and translations | POST | `/admin/content/{id}/translate/{lang}/revert/{rev_id}` | `admin_translation::translation_revert` | `item_translation_revert` |
| gather, text formats, languages and translations | POST | `/admin/gather/create` | `gather_admin::create_submit` | pending |
| gather, text formats, languages and translations | POST | `/admin/gather/{id}/clone` | `gather_admin::clone_query` | pending |
| gather, text formats, languages and translations | POST | `/admin/gather/{id}/delete` | `gather_admin::delete_query` | pending |
| gather, text formats, languages and translations | POST | `/admin/gather/{id}/restore` | `gather_admin::restore_submit` | `gather_restore` |
| gather, text formats, languages and translations | POST | `/admin/gather/{id}/save` | `gather_admin::save_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/appearance` | `admin_appearance::appearance_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/appearance/customise` | `admin_customise::customise_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/appearance/images` | `admin_theme_images::submit` | `theme_images_set` |
| stage, workflow, configuration, appearance | POST | `/admin/appearance/preview` | `admin_customise::preview` | allowlisted: theme preview: keeps unsaved settings in the session alone, changes no site data |
| stage, workflow, configuration, appearance | POST | `/admin/appearance/use` | `admin_customise::use_theme` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/image-styles/add` | `admin_image_style::add_style_submit` | `image_style_create` |
| stage, workflow, configuration, appearance | POST | `/admin/config/image-styles/sets/add` | `admin_image_style::add_set_submit` | `image_set_create` |
| stage, workflow, configuration, appearance | POST | `/admin/config/image-styles/sets/{name}/delete` | `admin_image_style::delete_set_submit` | `image_set_delete` |
| stage, workflow, configuration, appearance | POST | `/admin/config/image-styles/sets/{name}/edit` | `admin_image_style::edit_set_submit` | `image_set_update` |
| stage, workflow, configuration, appearance | POST | `/admin/config/image-styles/{name}/delete` | `admin_image_style::delete_style_submit` | `image_style_delete` |
| stage, workflow, configuration, appearance | POST | `/admin/config/image-styles/{name}/edit` | `admin_image_style::edit_style_submit` | `image_style_update` |
| stage, workflow, configuration, appearance | POST | `/admin/config/oauth/registration` | `oauth_pages::set_registration` | `oauth_registration_set` |
| stage, workflow, configuration, appearance | POST | `/admin/config/oauth/{id}/revoke` | `oauth_pages::revoke_submit` | `oauth_client_revoke` |
| stage, workflow, configuration, appearance | POST | `/admin/config/performance` | `admin_performance::handle_post` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/plugins/off` | `admin_site_plugins::turn_off` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/plugins/on` | `admin_site_plugins::turn_on` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/site` | `admin_config::site_config_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/site/maintenance` | `admin_config::maintenance_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/site/test-email` | `admin_config::test_email` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/webhooks/add` | `admin_webhook::add_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/webhooks/{id}/delete` | `admin_webhook::delete_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/webhooks/{id}/deliveries/{delivery}/redeliver` | `admin_webhook::redeliver` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/webhooks/{id}/edit` | `admin_webhook::edit_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/webhooks/{id}/rotate` | `admin_webhook::rotate` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/config/webhooks/{id}/test` | `admin_webhook::send_test` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/preferences` | `admin_shell::preferences_save` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/preferences/nav` | `admin_shell::save_nav_state` | allowlisted: the signed in person's own admin menu open state (a per user display preference, not site content) |
| stage, workflow, configuration, appearance | POST | `/admin/proposals/{id}/apply` | `admin_proposals::apply_proposal` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/proposals/{id}/reject` | `admin_proposals::reject_proposal` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/recovery` | `recovery::admin_recovery_save` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/reports/page-not-found/settings` | `admin_reports::save_page_not_found_settings` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/stage/select` | `admin::select_stage` | allowlisted: session plumbing: the stage indicator's form for which stage this session works in, not site data |
| stage, workflow, configuration, appearance | POST | `/admin/stage/switch` | `admin::switch_stage` | allowlisted: session plumbing: which stage this session views, not site data |
| stage, workflow, configuration, appearance | POST | `/admin/structure/stages/add` | `admin_stage::add_stage_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/structure/stages/{id}/delete` | `admin_stage::delete_stage` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/structure/stages/{id}/edit` | `admin_stage::edit_stage_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/structure/tiles/add` | `tile_admin::add_tile_submit` | `tile_create`, `tile_update` |
| stage, workflow, configuration, appearance | POST | `/admin/structure/tiles/{id}/delete` | `tile_admin::delete_tile` | `tile_delete` |
| stage, workflow, configuration, appearance | POST | `/admin/structure/tiles/{id}/edit` | `tile_admin::edit_tile_submit` | `tile_create`, `tile_update` |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai-budgets` | `admin_ai_budget::save_budget_config` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai-budgets/user/{id}` | `admin_ai_budget::save_user_override` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai-chat` | `admin_ai_chat::save_chat_config` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai-providers/add` | `admin_ai_provider::add_provider_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai-providers/defaults` | `admin_ai_provider::save_defaults` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai-providers/{id}/delete` | `admin_ai_provider::delete_provider` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai-providers/{id}/edit` | `admin_ai_provider::edit_provider_submit` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai-providers/{id}/test` | `admin_ai_provider::test_provider` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai/feature/{name}/{turn}` | `admin_ai_switch::feature` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai/off` | `admin_ai_switch::off` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai/off/confirm` | `admin_ai_switch::confirm` | pending |
| stage, workflow, configuration, appearance | POST | `/admin/system/ai/on` | `admin_ai_switch::on` | pending |
| search, queue, timers, plugins | POST | `/admin/config/search` | `admin_search::save_form` | pending |
| search, queue, timers, plugins | POST | `/admin/network/plugins` | `admin_network::save_policies` | pending |
| search, queue, timers, plugins | POST | `/admin/network/sites` | `admin_network::create_site` | pending |
| search, queue, timers, plugins | POST | `/admin/network/sites/{site}/domains` | `admin_network::add_domain` | pending |
| search, queue, timers, plugins | POST | `/admin/network/sites/{site}/domains/primary` | `admin_network::set_primary_domain` | pending |
| search, queue, timers, plugins | POST | `/admin/network/sites/{site}/domains/remove` | `admin_network::remove_domain` | pending |
| search, queue, timers, plugins | POST | `/admin/network/sites/{site}/members` | `admin_network::add_member` | pending |
| search, queue, timers, plugins | POST | `/admin/network/sites/{site}/members/remove` | `admin_network::remove_member` | pending |
| search, queue, timers, plugins | POST | `/admin/network/sites/{site}/plugins/assign` | `admin_network::assign_plugin` | pending |
| search, queue, timers, plugins | POST | `/admin/network/sites/{site}/plugins/unassign` | `admin_network::unassign_plugin` | pending |
| search, queue, timers, plugins | POST | `/admin/network/sites/{site}/status` | `admin_network::set_status` | pending |
| search, queue, timers, plugins | POST | `/admin/plugins/toggle` | `plugin_admin::toggle_plugin` | pending |
| search, queue, timers, plugins | POST | `/admin/plugins/{name}/settings` | `plugin_admin::plugin_settings_submit` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/cron` | `admin_reports::run_cron_now` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/cron/queue-runner` | `admin_reports::save_queue_runner_settings` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/cron/scheduler` | `admin_reports::save_scheduler_settings` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/mail/suppressions` | `admin_mail::suppress_address` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/mail/suppressions/remove` | `admin_mail::remove_suppression` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/mail/{id}/cancel` | `admin_mail::cancel_message` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/mail/{id}/retry` | `admin_mail::retry_message` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/timers/settings` | `admin_timers::save_settings` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/timers/{id}/edit` | `admin_timers::edit_submit` | pending |
| search, queue, timers, plugins | POST | `/admin/reports/timers/{id}/{action}` | `admin_timers::row_action` | pending |
| search, queue, timers, plugins | ANY | `/{plugin page route}` | `plugin_api::tap_page` | allowlisted: a plugin's own page route (tap_page): its writes go through the host functions the manifest declares; plugins calling tools is out of scope here |
| sign in, installer and plumbing | POST | `/_in/{endpoint_id}` | `inbound::receive` | allowlisted: inbound provider event, authenticated by the endpoint's scheme, not by a person |
| sign in, installer and plumbing | POST | `/cron/status` | `cron::run_cron_status_key` | allowlisted: machine trigger of the scheduler, authenticated by its key, not by a person |
| sign in, installer and plumbing | POST | `/cron/{key}` | `cron::run_cron` | allowlisted: machine trigger of the scheduler, authenticated by its key, not by a person |
| sign in, installer and plumbing | POST | `/install/admin` | `install::install_admin_submit` | allowlisted: the installer: runs before any account or tool exists |
| sign in, installer and plumbing | POST | `/install/site` | `install::install_site_submit` | allowlisted: the installer: runs before any account or tool exists |
| sign in, installer and plumbing | POST | `/mail/webhook/mailgun` | `mail_webhook::mailgun` | allowlisted: inbound webhook, authenticated by the provider's signature, not by a person |
| sign in, installer and plumbing | POST | `/oauth/authorize` | `oauth::decide` | allowlisted: a person's consent to an OAuth client: a tool is what a token can call, and no token may let another program in |
| sign in, installer and plumbing | POST | `/oauth/register` | `oauth::register` | allowlisted: OAuth endpoint: a client introduces itself, before it has any credential a tool call could carry |
| sign in, installer and plumbing | POST | `/oauth/revoke` | `oauth::revoke` | allowlisted: OAuth endpoint: authenticated by the client and grant, not by a session |
| sign in, installer and plumbing | POST | `/oauth/token` | `oauth::token` | allowlisted: OAuth endpoint: authenticated by the client and grant, not by a session |
| sign in, installer and plumbing | POST | `/system/ajax` | `admin::ajax_callback` | allowlisted: form plumbing: re-renders a form for a plugin's ajax callback and saves nothing |
| sign in, installer and plumbing | POST | `/user/login` | `auth::login_form_submit` | allowlisted: sign in: nobody is signed in yet, so there is no principal to invoke as |
| sign in, installer and plumbing | POST | `/user/login/json` | `auth::login` | allowlisted: sign in: nobody is signed in yet, so there is no principal to invoke as |
| sign in, installer and plumbing | POST | `/user/login/verify` | `sign_in::verify` | allowlisted: sign in: takes the second factor's code before a session exists, which no tool may take or record |
| sign in, installer and plumbing | POST | `/user/logout` | `auth::logout` | allowlisted: sign out: ends the session, changes no site data |
| sign in, installer and plumbing | POST | `/user/password-reset` | `password_reset::request_reset` | allowlisted: password reset request by a visitor who is not signed in |
| sign in, installer and plumbing | POST | `/user/password-reset/{token}` | `password_reset::set_password` | allowlisted: password reset by a mailed token, not by a session |
| sign in, installer and plumbing | POST | `/user/recover` | `recovery::recover_submit` | allowlisted: account recovery by a visitor who cannot sign in |
| sign in, installer and plumbing | POST | `/user/recover/choose` | `recovery::recover_choose` | allowlisted: account recovery by a visitor who cannot sign in |
| sign in, installer and plumbing | POST | `/user/recover/reset` | `recovery::recover_reset` | allowlisted: account recovery by a visitor who cannot sign in |
| sign in, installer and plumbing | POST | `/user/recover/start` | `recovery::recover_start` | allowlisted: account recovery by a visitor who cannot sign in |
| sign in, installer and plumbing | POST | `/user/recover/verify` | `recovery::recover_verify` | allowlisted: account recovery by a visitor who cannot sign in |
| sign in, installer and plumbing | POST | `/user/register` | `auth::register_form_submit` | allowlisted: sign up by a visitor: no principal exists yet; the account is made by the registration flow |
| sign in, installer and plumbing | POST | `/user/register/json` | `auth::register_json` | allowlisted: sign up by a visitor: no principal exists yet; the account is made by the registration flow |
| sign in, installer and plumbing | POST | `/user/webauthn/login/finish` | `webauthn::login_finish` | allowlisted: WebAuthn sign in ceremony: the browser and the authenticator, before a session exists |
| sign in, installer and plumbing | POST | `/user/webauthn/login/start` | `webauthn::login_start` | allowlisted: WebAuthn sign in ceremony: the browser and the authenticator, before a session exists |
| sign in, installer and plumbing | POST | `/user/webauthn/proof/start` | `webauthn::proof_start` | allowlisted: WebAuthn ceremony: the challenge for a passkey that proves the account is its owner's, answered by the authenticator; it changes no site data |
| sign in, installer and plumbing | POST | `/user/webauthn/register/finish` | `webauthn::register_finish` | allowlisted: WebAuthn registration ceremony: a challenge answered by the authenticator |
| sign in, installer and plumbing | POST | `/user/webauthn/register/start` | `webauthn::register_start` | allowlisted: WebAuthn registration ceremony: a challenge answered by the authenticator |

<!-- END GENERATED: tools coverage -->
