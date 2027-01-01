# Plugin capabilities

What each key under `[capabilities]` in a plugin's `{name}.info.toml` grants,
and what it costs to grant it. This is the page to read before installing a
plugin: the manifest is the whole of what a plugin may do, and the kernel
enforces it.

A manifest with no `[capabilities]` table gets nothing: no host interface, no
tables, no `raw_sql`. A plugin that declares the table gets exactly what it
names. The struct is `PluginCapabilities` (`crates/kernel/src/plugin/info_parser.rs`).

```toml
[capabilities]
host_interfaces = ["logging", "query", "item-api"]
db_tables       = []         # tables beyond the ones the plugin's migrations create
site_tables     = []         # own tables whose rows each belong to one site
raw_sql         = false
item_background = false
```

## The keys

| Key | Default | Grants |
|---|---|---|
| `host_interfaces` | `[]` | The host interfaces the plugin's linker exposes. A call to one it did not declare cannot link. The names are in [the list below](#host-interfaces). |
| `db_tables` | `[]` | Tables the `db` calls and `query` may reach beyond the ones the plugin's own migrations create. The kernel's own tables are closed to plugins: a manifest that names one is refused and the plugin does not load. See [Kernel tables](#kernel-tables). |
| `site_tables` | `[]` | The plugin's own tables whose rows each belong to one site. See [`site_tables`](#site_tables). Added in 0.107.0 (BG54a). |
| `raw_sql` | `false` | `db.query-raw` and `db.execute-raw`. See [`raw_sql`](#raw_sql). |
| `item_background` | `false` | `item-api` and content reads through `query` from cron and the queue worker, where there is no user, with kernel authority. Without it those calls are refused (-61). |
| `ai_background` | `false` | `ai-request` from cron and the queue worker, charged to the plugin's own budget. |
| `user_directory` | `false` | `user-api.load-users`, `find-user-by-name` and `find-users-by-name-prefix`: public facts about other members, by id, exact name or name prefix. Never an address. |
| `mail_users` | `false` | `mail.send-to-user`: mail a member by id, the kernel resolving the address. |
| `mail_addresses` | `false` | `mail.send-to-address`: mail one address the plugin supplies, such as a booking guest's. Needs the operator to name the plugin in `PLUGIN_MAIL_ADDRESS_ALLOW` too; without both the call is refused (-59). |
| `http_max_transfer` | 1 MB | The byte ceiling of one streaming HTTP fetch, clamped to 16 MB. |
| `public_functions` | `[]` | Functions other plugins may call through `plugin-api.invoke`. |

## Host interfaces

`item-api`, `db`, `variables`, `request-context`, `user-api`, `cache-api`,
`plugin-api`, `logging`, `ai-api`, `crypto-api`, `http`, `queue`, `mail`,
`text-format`, `query`, `vocabulary`, `timer`, `group-api`, `geo`, `doc-convert`, `message`, `vote`. What each holds is in `crates/wit/kernel.wit` and
[plugin-development.md](plugin-development.md#host-functions).

Two of them are how a plugin does ordinary website work without `raw_sql`:

- **`query`** runs a Gather definition. Over content it reads for the request's
  viewer, on the request's stages, in its language, and returns each row's URL;
  the plugin cannot switch any of that off. Over the plugin's own tables it
  reads them as they are, with grouping and aggregates.
- **`item-api`** reads and writes items and their translations through the
  kernel's item service, which decides access, fires the item taps and keeps
  the item cache right.

- **`doc-convert`** (B297c) converts a stored file (DOCX, ODT, PDF or plain
  text) to Markdown: `convert-file(file-id, options-json)` returns
  `{markdown, images, report}`, saving the document's images as permanent files
  of the source file's owner. In a request the acting user must be able to view
  the file. From cron or the queue worker the plugin must also declare
  `item_background`, else the call is `denied`. The `trovato_doc_ingest` plugin ([guide](doc-ingest.md)) uses it. A PDF with no text layer is
  `needs-ocr`, its own answer. Errors are `-120` to `-126`
  ([plugin-error-codes.md](plugin-error-codes.md)). The service and its
  limits are in [document-conversion.md](design/document-conversion.md).

`db` covers the plugin's own tables: `select`, `insert`, `update` and `delete`
with conditions, `upsert`, `insert-many` up to 500 rows, and `batch`, up to 50 writes in one transaction.

`timer` sets, reads and cancels the plugin's own precise timers, and the
kernel calls `tap_timer` when one is due. Its table, `scheduled_timer`, is on
the protected floor: no `raw_sql` plugin reads or writes another owner's
timers. See [plugin-timers.md](plugin-timers.md).

## Kernel tables

A plugin reaches its own tables and none of the kernel's. Every table and view
the kernel's migrations make, and every name PostgreSQL or the migration ledger
keeps for itself (`pg_...`, `information_schema`, `_sqlx...`), is refused in the
structured `db` calls and in raw SQL with `ERR_TABLE_NOT_DECLARED` (-16). The
host log names the plugin, the table and what to use instead. Reading a kernel
table is refused as writing one is.

| For | Use |
|---|---|
| Content: items, their fields, translations and addresses | `query` to list, `item-api` to load and save |
| Accounts | `user-api` |
| Settings | `variables`, and `[config.settings]` in the manifest |
| Background work and precise times | `queue`, `timer` |
| Mail | `mail` |
| The acting user's votes on items and comments | `vote` |
| Groups and their members | `group-api` |
| Tags, and the vocabularies the plugin owns | `vocabulary` |

A manifest that names a kernel table in `db_tables` or under `[config] tables`
is refused when it is read, with an error that names the plugin and the table. A
migration that says `CREATE TABLE IF NOT EXISTS` with a kernel table's name still
runs, so a table can move from a plugin to the kernel, and gives the plugin no
access.

The kernel's parser does not read every statement as PostgreSQL does, so a few
shapes are refused (`ERR_DDL_REJECTED`, -11) over the plugin's own tables too:
`ONLY` before a table's name, the `TABLE name` command, a reserved word used as a
name or a label without quotes or `AS`, a comment or a quote written directly
after an operator the parser reads on from (`&>'a'`), a string continued on the
next line, and a name with Unicode escapes (`U&"..."`). The host log says which.

The only way past the rule is one entry in `EXCEPTIONS`
(`crates/kernel/src/plugin/db_policy.rs`): one plugin, one table, to read or to
write, with the reason beside it. It exists for shipped plugins that no host
interface serves. The tables that hold secrets or grants (`PROTECTED_TABLES` in
the same file) stay closed to raw SQL for every plugin, exceptions included.

The admin plugin listing shows the tables each manifest declares beside its raw
SQL mark.

## `site_tables`

On a hosted network one install serves many sites. A table listed here holds
rows that each belong to one site, and the kernel keeps them apart:

- After the plugin's migrations run, on every start, the kernel gives each
  listed table a `tenant_id` column (the network tenant by default, so every
  existing row and every row of a single site is the network's, as before),
  an index on it, and every unique key and unique index rebuilt to lead with
  it. The primary key is left as it is.
- On a site's own host, a structured `db` call (`select`, `insert`,
  `insert-many`, `update`, `delete`, `upsert`, `batch`) over the table reads
  only that site's rows and stores that site: an insert's `tenant_id` is the
  site's whatever the plugin sent, an update or delete reaches the site's rows
  only and may not set `tenant_id` (-14), and an upsert's conflict is the
  site's row of the key. Off a site's host nothing changes.
- On a site's own host, raw SQL naming the table is refused (-16) until raw
  SQL is scoped too (BG54b). The exception is the three tables whose triggers
  store each row's item's site (`book_page`, `editing_lock`,
  `doc_ingest_status`): their plugins' raw SQL reads and
  writes them by item on a site's host as it did before they were declared.
- On a site's own host, a structured write to one of those three tables that
  names an item the site does not hold is refused (-60): the trigger would
  store that item's site.

Each listed table must also be in `db_tables` and be created by the plugin's
own migrations, in lowercase; a kernel table cannot be listed. A table in `db_tables`
needs the `db` host interface unless it is also in `site_tables`: a plugin
whose tables only the kernel reads and writes declares them per site without
`db`, as `trovato_content_translation` does. A unique key widens to
`(tenant_id, ...)`, so the plugin's own raw `ON CONFLICT (...)` over such a
key must name `tenant_id` too; a structured upsert finds the widened key by
itself. The old key is gone once the kernel widens it, so a release that
first lists a table with a unique key also ships its raw conflict targets
with `tenant_id`, and the previous release of the plugin, which names the
old key, cannot run against the widened table: list such a table in a
release that is not served beside the one before it.

The kernel's own per site tables (items, comments, categories, aliases,
menus, tiles, files, redirects, group types and the rest) are scoped the
same way on a site's host without being listed, where a group type or a
gather whose `tenant_id` is `NULL` is the network's: read by every site,
written by none. The table `category` is closed to every plugin: the host
functions for vocabularies answer with the request's site's, and off a site's own
host with the main site's.

An operator whose plugin ran on one site before it listed a table moves the
network's rows onto that site with
`trovato plugin site-tables <plugin> --assign <site>` (`--dry-run` counts
and writes nothing), allowed when the plugin is `operator_assigned` to that
site alone. The design is "Plugin storage per site" in
[hosted-tenancy.md](design/hosted-tenancy.md#plugin-storage-per-site).

## `raw_sql`

> `raw_sql` lets a plugin run SQL the kernel does not compile: it can read and
> write other plugins' tables, and any kernel table opened to that plugin, with
> no viewer, stage or language applied, so grant it only to a plugin you trust
> with that data, and only when the query seam and the structured `db` writes
> cannot express what it does.

What the kernel still checks on a raw statement: it is parsed as PostgreSQL and
judged as a tree, `query-raw` takes one read and runs in a `READ ONLY`
transaction, `execute-raw` takes one `INSERT`, `UPDATE` or `DELETE`, neither may
name a table [closed to the plugin](#kernel-tables) or call a function that is
not [listed](#functions-raw-sql-may-call), and a statement that does not parse is
refused. What it does
not check is which rows the statement reads: unpublished items, other stages,
fields a visitor may not see. That is the risk an administrator takes on.

**A listing that shows items must pass their ids through `visible-items`.** A
plugin that finds items with `query-raw` (it needs a join on its own table or a
filter on a JSON field) has applied no access rule to them. Before it renders a
title, a link or a count, it hands the ids to `host::visible_items(&ids, "view")`
(`item-api` `visible-items`), which returns, in the order given, the ids the
current viewer may open by the same rule the item page applies; ids that name no
item are dropped, and at most 1,000 go in one call (more is `ERR_ITEM_VISIBLE_IDS_TOO_MANY`,
-68). Declare `item-api` in `host_interfaces`. Used on a page, it is one batched
read, not one per id. Over an administrator it returns every id that exists.

What still needs it, because Gather will not compile it: recursive CTEs, window
functions, extension operators, and locking reads such as
`FOR UPDATE SKIP LOCKED` in a writing CTE. A listing, a sitemap, an index sorted
by a field, a lookup by URL, a translation sync, an upsert, a batch insert and a
count per group do not: `plugins/test_site_queries` does all of them with no
`raw_sql`.

### Functions raw SQL may call

A raw statement may call the functions below and no others, wherever the call
stands. None of them runs SQL text, reads a file, changes the session, or reads
a table, a sequence or a setting by its name. Anything else is refused with -11
(`ERR_DDL_REJECTED`), and the log line `plugin raw SQL rejected` names the
plugin and the function.

<!-- functions -->

| For | Functions |
|---|---|
| Conditions | `coalesce`, `greatest`, `least`, `nullif`, `num_nonnulls`, `num_nulls` |
| Aggregates | `array_agg`, `avg`, `bit_and`, `bit_or`, `bit_xor`, `bool_and`, `bool_or`, `corr`, `count`, `covar_pop`, `covar_samp`, `every`, `grouping`, `json_agg`, `json_object_agg`, `jsonb_agg`, `jsonb_object_agg`, `max`, `min`, `mode`, `percentile_cont`, `percentile_disc`, `range_agg`, `range_intersect_agg`, `regr_avgx`, `regr_avgy`, `regr_count`, `regr_intercept`, `regr_r2`, `regr_slope`, `regr_sxx`, `regr_sxy`, `regr_syy`, `stddev`, `stddev_pop`, `stddev_samp`, `string_agg`, `sum`, `var_pop`, `var_samp`, `variance` |
| Windows | `cume_dist`, `dense_rank`, `first_value`, `lag`, `last_value`, `lead`, `nth_value`, `ntile`, `percent_rank`, `rank`, `row_number` |
| Text | `ascii`, `bit_length`, `btrim`, `char_length`, `character_length`, `chr`, `concat`, `concat_ws`, `format`, `initcap`, `is_normalized`, `left`, `length`, `lower`, `lpad`, `ltrim`, `md5`, `normalize`, `octet_length`, `overlay`, `parse_ident`, `position`, `quote_ident`, `quote_literal`, `quote_nullable`, `regexp_count`, `regexp_instr`, `regexp_like`, `regexp_match`, `regexp_matches`, `regexp_replace`, `regexp_split_to_array`, `regexp_split_to_table`, `regexp_substr`, `repeat`, `replace`, `reverse`, `right`, `rpad`, `rtrim`, `split_part`, `starts_with`, `string_to_array`, `string_to_table`, `strpos`, `substr`, `substring`, `to_hex`, `translate`, `trim`, `upper` |
| Bytes and hashes | `bit_count`, `convert_from`, `convert_to`, `decode`, `encode`, `get_bit`, `get_byte`, `hashtext`, `hashtextextended`, `set_bit`, `set_byte`, `sha224`, `sha256`, `sha384`, `sha512` |
| Numbers | `abs`, `acos`, `acosd`, `acosh`, `asin`, `asind`, `asinh`, `atan`, `atan2`, `atan2d`, `atand`, `atanh`, `cbrt`, `ceil`, `ceiling`, `cos`, `cosd`, `cosh`, `cot`, `cotd`, `degrees`, `div`, `exp`, `factorial`, `floor`, `gcd`, `lcm`, `ln`, `log`, `log10`, `min_scale`, `mod`, `pg_size_pretty`, `pi`, `pow`, `power`, `radians`, `random`, `round`, `scale`, `sign`, `sin`, `sind`, `sinh`, `sqrt`, `tan`, `tand`, `tanh`, `trim_scale`, `trunc`, `width_bucket` |
| Dates and times | `age`, `clock_timestamp`, `current_time`, `current_timestamp`, `date`, `date_bin`, `date_part`, `date_trunc`, `extract`, `isfinite`, `justify_days`, `justify_hours`, `justify_interval`, `localtime`, `localtimestamp`, `make_date`, `make_interval`, `make_time`, `make_timestamp`, `make_timestamptz`, `now`, `statement_timestamp`, `timezone`, `to_char`, `to_date`, `to_number`, `to_timestamp`, `transaction_timestamp` |
| Arrays and sets | `array_append`, `array_cat`, `array_dims`, `array_fill`, `array_length`, `array_lower`, `array_ndims`, `array_position`, `array_positions`, `array_prepend`, `array_remove`, `array_replace`, `array_to_string`, `array_upper`, `cardinality`, `generate_series`, `generate_subscripts`, `trim_array`, `unnest` |
| Making JSON | `array_to_json`, `json_array`, `json_arrayagg`, `json_build_array`, `json_build_object`, `json_object`, `json_objectagg`, `jsonb_build_array`, `jsonb_build_object`, `jsonb_object`, `row_to_json`, `to_json`, `to_jsonb` |
| Reading json | `json_array_elements`, `json_array_elements_text`, `json_array_length`, `json_each`, `json_each_text`, `json_exists`, `json_extract_path`, `json_extract_path_text`, `json_object_keys`, `json_populate_record`, `json_populate_recordset`, `json_query`, `json_strip_nulls`, `json_to_record`, `json_to_recordset`, `json_typeof`, `json_value` |
| Reading jsonb | `jsonb_array_elements`, `jsonb_array_elements_text`, `jsonb_array_length`, `jsonb_each`, `jsonb_each_text`, `jsonb_extract_path`, `jsonb_extract_path_text`, `jsonb_insert`, `jsonb_object_keys`, `jsonb_path_exists`, `jsonb_path_exists_tz`, `jsonb_path_match`, `jsonb_path_match_tz`, `jsonb_path_query`, `jsonb_path_query_array`, `jsonb_path_query_array_tz`, `jsonb_path_query_first`, `jsonb_path_query_first_tz`, `jsonb_path_query_tz`, `jsonb_populate_record`, `jsonb_populate_recordset`, `jsonb_pretty`, `jsonb_set`, `jsonb_set_lax`, `jsonb_strip_nulls`, `jsonb_to_record`, `jsonb_to_recordset`, `jsonb_typeof` |
| Text search | `array_to_tsvector`, `json_to_tsvector`, `jsonb_to_tsvector`, `numnode`, `phraseto_tsquery`, `plainto_tsquery`, `querytree`, `setweight`, `strip`, `to_tsquery`, `to_tsvector`, `ts_delete`, `ts_filter`, `ts_headline`, `ts_rank`, `ts_rank_cd`, `tsquery_phrase`, `tsvector_to_array`, `websearch_to_tsquery` |
| Ranges, enums and addresses | `abbrev`, `broadcast`, `datemultirange`, `daterange`, `enum_first`, `enum_last`, `enum_range`, `family`, `host`, `hostmask`, `inet_merge`, `inet_same_family`, `int4multirange`, `int4range`, `int8multirange`, `int8range`, `isempty`, `lower_inc`, `lower_inf`, `masklen`, `multirange`, `netmask`, `network`, `nummultirange`, `numrange`, `range_merge`, `set_masklen`, `tsmultirange`, `tsrange`, `tstzmultirange`, `tstzrange`, `upper_inc`, `upper_inf` |
| Identifiers | `gen_random_uuid` |
| Shapes | `box`, `circle`, `point` |
| Casts | `bool`, `float4`, `float8`, `int2`, `int4`, `int8`, `text` |
| Locks | `pg_advisory_xact_lock`, `pg_advisory_xact_lock_shared`, `pg_try_advisory_xact_lock`, `pg_try_advisory_xact_lock_shared` |

<!-- /functions -->

`current_date`, `current_user` and the other values written without parentheses
work too, except in `FROM`. Operators work, those of an installed extension
included (`<=>` of pgvector). What does not, beside a function that is not
listed:

- A schema other than PostgreSQL's own before the name: `pg_catalog.lower(x)`
  runs, `public.lower(x)` does not. So a function your own migration creates, or
  an extension's, cannot be called from raw SQL; a trigger or a column default
  that calls it still can.
- `OPERATOR(schema.+)`, and the types that look a name up in the server's
  catalog: `regclass`, `regproc` and their kind, `aclitem`, and the rows of the
  catalog's own tables (`NULL::pg_class`). Those names, and every other name that
  begins `pg_`, cannot be used for a column or a label either. `regconfig` works.
  To learn whether your own table is there, query it: the call fails when it is
  not.
- `x ISNULL`: write `x IS NULL`. Neither `isnull` nor `notnull` can be a label
  without quotes.
- A name after a dot that PostgreSQL can read as a call. It calls a function of
  one argument written as a field of that argument, so `(x).pg_sleep` is
  `pg_sleep(x)`. After a value in brackets only `key`, `value`, `ordinality`,
  `lexeme`, `positions`, `weights` and the functions above can follow, so select a
  composite value whole and read its fields in the plugin. After the
  alias of a function in `FROM`, name its columns to use any other:
  `FROM unnest($1::text[]) AS t(slug)`, then `t.slug`. Give that alias to nothing
  else in the statement, a table in another subquery included.

- A listed name, or a name after a table's alias, for which PostgreSQL would call
  a function that is not its own. `lower(x)` runs `public.lower(varchar)` where
  somebody made one and `x` is a `varchar`. When the database has such a
  function, write `pg_catalog.lower(x)`, and give a column that has a function's
  name another. The kernel reads which there are when it starts and whenever
  plugin migrations run; after you make one by hand, run `trovato cache clear`.

To wait, or to try your plugin against the statement timeout, use a query that is
slow by itself: `pg_sleep` is not listed. If a function you need is plain in the
sense above and in every PostgreSQL release from 15 on, ask for it with an issue.
`json_exists`, `json_query` and `json_value` need PostgreSQL 17, and the SQL form
of `json_array` and its like needs 16.

### Where a grant shows

Every holder is visible in three places:

- the manifest, `raw_sql = true` under `[capabilities]`;
- the admin plugin listing (`/admin/plugins`), which marks each holder
  **raw SQL** and says above the table how many hold it;
- the boot log, one warning naming every loaded holder:
  `plugins holding raw_sql: SQL the kernel does not compile, with no viewer, stage or language applied plugins=trovato_scheduled_publishing`.
  It names the loaded (enabled) holders; the listing marks every holder on
  disk, enabled or not.

![The admin plugin listing: a note above the table counts the plugins holding raw_sql, each holder carries a raw SQL mark, and each plugin lists the tables it declares](images/plugin-listing-raw-sql.png)

The design, and why `raw_sql` stays one flag rather than a read and a write
grant, is [plugin-query-surface.md](design/plugin-query-surface.md) (D-60).

## Inbound provider events

The kernel receives signed provider events at `POST /_in/{endpoint}`, stores each
once and queues a job (queue `inbound`, payload `{"event": <id>}`) to the
endpoint's owning plugin on the routed tenant
([design](design/inbound-events.md)). The plugin calls to read an event and
maintain its routes arrive with B484b; nothing in a manifest enables the
intake yet.
