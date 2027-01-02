# Provider slots

A slot is a named place where the kernel lets plugins stand in for one of its
backends. The kernel names the slot, fixes its contract and its mode; the
built in backend is a provider behind that same contract; a plugin offers to
fill the slot in its manifest; and only the operator chooses which providers
take part, and in what order. This page is the runway for every slot after the
first. The first is `mail.transport`; the second, `message.send`, adds a queue
and a worker of its own on the same shape.

## Three ways a plugin takes part

| Way | Who receives it | Example | Who decides the outcome |
|---|---|---|---|
| Notification tap | every enabled plugin that implements it | `tap_item_insert`, `tap_cache_purge` | nobody; the answers are ignored |
| Vote tap | every enabled plugin may answer; the kernel folds the answers | `tap_item_access`, `tap_field_access`, `tap_account_recovery` | the kernel's fold; built in providers ride the same contract |
| Slot | only the providers the operator names | `tap_slot_mail_transport` | the slot's mode and its own rule |

A notification tap tells plugins something happened. A vote tap asks every
plugin a question about a decision the kernel owns. A slot replaces a backend:
exactly the providers the operator listed are called, and a plugin that merely
offers a slot is loaded as usual but its slot tap is never called. The kernel
logs such an unchosen provider once at startup.

## The pieces

- **The registry**, `crates/kernel/src/slots/mod.rs`: a fixed, compiled in list
  of `SlotDef`: the id (dotted lowercase, `mail.transport`), the tap that fills
  it, the built in provider's name, the mode, the failure rule, and the host
  interfaces a provider must not declare. There is no dynamic registration. A new
  slot is a kernel change, by design.
- **The setting**, one environment variable per slot, `SLOT_` plus the id in
  capitals with dots as underscores (`SLOT_MAIL_TRANSPORT`). A value is
  `builtin`, `plugin:<machine name>`, or for a `chain` or `all` slot a comma
  separated list of those, each provider at most once. It is environment, not
  admin configuration: no plugin, admin form or config import can change it.
- **The pace**, in the plugin manifest: `[slots.min_interval_ms]` maps a slot id to the
  least milliseconds between two calls to this provider. Only a slot whose vendor
  limits callers needs it; the slot's own service enforces it (`geo.geocode` does).
- **The offer**, in the plugin manifest: `[slots] provides = ["mail.transport"]`.
  The plugin must implement the slot's tap, and must not declare a host
  interface the slot forbids. Both are checked when the manifest loads.
- **The check at startup**, after plugins load: every non built in provider named
  must be installed, enabled, offer the slot and implement its tap, or the server
  refuses to start, naming the slot, the plugin and the reason. One exception: an
  enabled provider refused for its name
  ([plugin names](../plugin-development.md#plugin-names)) stops no start. The
  slot does not work until that is put right, and the log says so.
- **The guard**: disabling a plugin that fills a chosen slot is refused in the
  admin and in `trovato plugin disable`, naming the slot and the setting to
  change first.
- **The tap name rule**: a slot's tap is `tap_slot_` plus the slot id with dots
  as underscores (`tap-slot-` plus the id with dots as dashes in the WIT):
  `mail.transport` is `tap_slot_mail_transport`. A slot that routes to another
  chain, like `mail.transport.bulk`, shares the tap and the contract.

## The three modes

Each mode is a few lines in `slots/mod.rs`. What differs between slots is the
failure rule, which the slot's own code writes.

**`one`**: exactly one provider; a list is refused. Fits a thing with one answer
and no sensible second opinion: a human check on a form, a translation engine.

**`chain`**: providers are tried in order. `slots::run_chain` runs an attempt
closure per provider and the closure says, for each result, whether the work is
`Done`, whether the provider `FallOver`s to the next, or whether the chain must
`Stop`. Fits a service where a second provider is a fallback: mail, geocoding,
messaging.

The rule that makes a chain safe is mail's. Mail falls over to the next
provider only when the current one is **certain it did not accept the message**:
a plugin's `temporary` answer (the contract defines `temporary` as "not
accepted"), an open circuit breaker, or for SMTP a failure before the message was
taken (connect, TLS, authentication, a 4xx reply). Anything ambiguous (a trap, a
timeout, unreadable output, an I/O error once the data started) ends the attempt
as a temporary failure *without* falling over, and the queue's backoff retries it
later from the top of the chain. So one attempt never reaches two providers. Delivery
is at least once, not exactly once: if a provider took the message and its answer
was lost, the retry can deliver it again (a provider may use the `Message-ID` to
deduplicate). A permanent failure
stops the chain. A slot whose work is not idempotent must write its rule this
carefully; a slot whose work is idempotent (a geocode lookup) can fall over on
any failure.

**`all`**: every listed provider is asked and the slot's own fold combines the
answers; `slots::ask_all` collects them. Fits a decision where any one provider's
objection counts: a malware scan where any "infected" refuses, a comment verdict
that combines scores. The registry defines the mode and unit tests it with a stand
in slot; `file.scan` is the first real slot to use it, and `comment.verdict`
is planned to follow.

## Routing is separate slots sharing one contract

Mail wants bulk mail on its own provider. The kernel does not grow a routing
language: `mail.transport.bulk` is a second slot, `chain` like the first, with the
same tap and the same contract. `SLOT_MAIL_TRANSPORT_BULK` defaults to whatever
`SLOT_MAIL_TRANSPORT` resolves to. A message with an unsubscribe address goes
through the bulk chain and every other message through the main chain. A plugin
that offers `mail.transport` fills the bulk slot too.

## When something becomes a slot

All of these should hold:

1. It reaches an outside vendor, so there is a real reason to swap the backend.
2. It runs per operation (a mail, a form, an upload), not per field or per row.
   Every call is a WebAssembly call with time and memory budgets and a cap on tap
   input and output (8 MiB, `trovato_sdk::abi::PLUGIN_IO_MAX_BYTES`).
3. It is off the security decision path.
4. Its contract can stay stable: a JSON request with a `v` field, a small answer.
5. Its failure can be contained: a failed provider is a retried or refused
   operation, never lost data and never a crashed worker.

## The never list

These stay native backends chosen by configuration, never slots: sessions;
permissions and access decisions; passwords; CSRF; the cache; routing; rendering;
the database; file storage and vector storage. A plugin that could wrap any of
them would put untrusted code on the security path or on every request.

## Adding a slot

1. Add a `SlotDef` to `SLOTS` in `slots/mod.rs`: `id`, `tap`, `builtin`, `mode`,
   `forbidden_interfaces`, `failure_rule` (a path to the code that decides) and `default_from` (the slot whose choice this one
   follows when its own setting is unset). The setting is read for every slot in
   `SLOTS` by `SlotChoices::from_settings`, the startup check (`check_providers`,
   called from `AppState::new`) and the guard against disabling a provider
   (`SlotChoices::disable_refusal`, used by the admin and the CLI) are generic
   over `SLOTS`, and the parser refuses a list for a `one` slot. Add parse tests
   for the new mode in `slots/mod.rs`, using a stand in `SlotDef` as they do.
2. Add the tap to the WIT (`crates/wit/kernel.wit`, additive), to `KNOWN_TAPS` in
   `plugin/info_parser.rs`, and the request and response types to
   `crates/plugin-sdk/src/types.rs`, with a `v` field on the request. Then run
   `UPDATE_AGENT_GUIDE=1 cargo test -p trovato-kernel --test agent_guide_test` to
   refresh the generated list in `AGENTS.md`.
3. Put the built in provider behind the same contract, so the kernel code that
   uses the slot sees one interface for the built in and plugin providers. For a
   plugin provider, dispatch the tap to exactly the plugin named, with
   `TapDispatcher::dispatch_to_plugin_outcome`, never `dispatch` (which calls every
   implementer). `services/mail_slot.rs` is the model, and `build_transport` is
   where `state.rs` turns the operator's choice into the providers.
   `services/message.rs` is the same pattern with its own queue table and worker,
   for a slot whose work is not mail.
   A slot whose work is idempotent and worth caching is a service of its own with the
   chain inside it: `services/geo.rs` is the model for that kind.
4. Write the shared contract test suite once and run it against the built in
   provider and against the example plugin (`crates/kernel/tests/mail_slot_test.rs`,
   `contract_suite`, is the model). `slots_test.rs` is the model for the startup
   refusal and the disable guard.
5. Write the failure rule: which failures fall over, which stop, which retry, with
   `slots::run_chain` (or `ask_all` for an `all` slot) as the helper. State it in
   the WIT comment and the SDK docs, and test each branch. A vendor that limits callers
   gets a `[slots.min_interval_ms]` entry in the provider manifest, which the slot's own
   service enforces (`services/geo.rs`).
6. Name the host interfaces a provider must not declare.
7. Document the setting in `.env.example`, `INSTALL.md` and the deployment page.
8. Ship one example plugin and a page for it, and add it to
   `scripts/ci-build-plugins.sh`. When the vendor plugin comes in a later
   change, ship a `plugins/test_*` fixture provider now (with
   `default_enabled = false`, added to the workspace members and to
   `scripts/ci-build-plugins.sh`), so the contract suite has a plugin to run
   against.
9. A provider that reads its own settings (a site key, an endpoint) does so
   through the `variables` host interface, so dispatch it with a
   `RequestState` that carries the tap services
   (`RequestState::new(user, state.tap_services().clone())`); one built with no
   services cannot read them. A slot that caches what a provider answers drops
   the cache where `site_config` is written (`site_config::bump_for_key`).
10. A slot whose provider loads anything into the page (a script, a frame)
    never writes markup the plugin gave it: the provider describes the element
    as data, the kernel validates it and renders it from its own template. Its
    origins join the policy once at startup through
    `SecurityHeaders::with_sources`, and only bare `https` origins; the human
    check slot is the model.

## The mail slot, as the worked example

`mail.transport` and `mail.transport.bulk`, both `chain`. The built in provider is
SMTP; `PluginMailTransport` adapts one plugin's tap to the same `MailTransport`
trait, with its own circuit breaker; `ChainMailTransport` holds the ordered
providers; `RoutedMailTransport` picks the main or bulk chain. The mail worker is
unchanged: it hands an `OutgoingMail` to a `MailTransport` and records, on the
`mail_outbox` row, which provider accepted it (`sent_via`). A plugin provider must
not declare the `mail` host interface, since a transport that could also send mail
through the kernel would send through itself. The plugin that ships with it is
`trovato_mail_postmark`.

## The message slot

`message.send`, `chain`, setting `SLOT_MESSAGE_SEND` (default `builtin`), tap
`tap_slot_message_send`. It sends short text messages (SMS, or a chat gateway)
through whichever vendor the operator chose. The built in provider refuses every
send, so a site with no provider never pretends to deliver: the send is refused
with "no message provider configured" and nothing is queued.

**The contract.** The request has `"v": 1` and `message_id` (stable across
retries, so a provider can deduplicate), `to` (E.164), `body` (plain text, at
most 1600 characters, the common concatenated SMS ceiling) and `sender` (the
operator's sender id, `MESSAGE_SENDER`, optional). The response is
`{"result":"accepted","reference":...,"message":...}` (the reference is the provider's own id and the message a note the kernel ignores,
optional), `{"result":"temporary","message":...}` (certain the message was not
accepted) or `{"result":"permanent","message":...}`. Anything else (a trap, a
timeout, unreadable output) is ambiguous, as for mail.

**The failure rule** is mail's: fall over only when the provider is certain it
did not accept, an ambiguous failure ends the attempt and the worker retries
later from the top of the chain, a permanent refusal stops the chain
(`services::message::ChainMessageTransport::deliver`). The built in provider
answers "certainly not accepted", so it never ends a chain it is named in.

**Forbidden host interfaces** are `db`, `mail` and `message`: a provider gets the
message and the vendor's HTTP API, cannot read the database, and cannot send
through the services it serves, so it cannot loop.

**Queue and worker.** One table, `message_outbox`, and one writer,
`MessageService::queue`: the CLI (`trovato message send <to> <body>`) and the
`message` host interface (`message-send(to, body)`, deny unless declared) both
go through it. The worker (`MessageWorker`) is the mail worker's shape: claims
due rows with `FOR UPDATE SKIP LOCKED`, backoff with jitter, a claim lease,
`sent_via` recording which provider accepted a row and `provider_reference` its
id for the message. It is started only when a plugin is chosen: rows queued
under an earlier choice wait for a provider rather than fail. Finished rows lose
their bodies after seven days and are deleted after ninety.

**Limits**, both refused at queue time with a clear error, counted and inserted
under one lock per site so concurrent callers cannot pass them together:
`MESSAGE_DAILY_LIMIT` (default 200 per site per 24 hours) and
`MESSAGE_RECIPIENT_HOURLY_LIMIT` (default 5 per recipient per hour); 0 means no
limit. A looping plugin costs real money. The recipient is normalised with
`content::field_value::telephone_e164`, the one E.164 function; a number without
a country prefix is refused before queueing.

**Privacy.** The recipient's number and the body go to the vendor the operator
chose, and are stored in `message_outbox` (bodies for seven days after the
message finishes). Say so in the site's privacy notice.

The plugin that ships with it is `trovato_message_twilio`.
## The geocode slot

`geo.geocode`, `chain`, setting `SLOT_GEO_GEOCODE` (default `builtin`), tap
`tap_slot_geo_geocode`. A provider must not declare the `db` or `mail` host
interface: it is handed an address and answers a point. Every lookup goes through
one `GeoService` (`services/geo.rs`), whether it comes from kernel code or from a
plugin through the `geo` host interface (`geocode(request-json) -> string`, deny
unless declared). The built in provider answers "not available": with only it
chosen, a valid lookup is `unavailable`, nothing is cached and nothing leaves the site.

**The contract.** The request is `{"v": 1, "address", "country"?, "language"?}`:
the address as one string of at most 512 characters, an optional two letter
country code to bias the answer, and the site language for the label. The answer
is discriminated by `result`:

- `found`: `latitude`, `longitude`, a normalised `label` and the provider's
  `accuracy` word (`house`, `street`, `city`, whatever the vendor says);
- `not_found`: the vendor knows no such place. An answer, not an error;
- `temporary`: the provider could not answer now, with a `message`;
- `permanent`: the request is refused and trying again cannot help, with a `message`.

The host interface returns the same JSON, plus `unavailable` when no provider
could answer (only the built in one is chosen). A failure to geocode is never an
error code, and **a geocoding failure never fails a save**: a plugin that fills a
point in `tap-field-validate` leaves it empty. The kernel refuses a request over
the limits (`permanent`, before any provider) and a `found` whose coordinates are
out of range counts as a failed attempt.

**The failure rule.** Geocoding is idempotent, so the chain falls over on any
failure that is not certain to repeat: `temporary`, a trap, a timeout, unreadable
output, coordinates out of range, a provider whose turn did not come in time.
`found` and `not_found` end the chain, and so does `permanent`. If every provider
failed the lookup is `temporary`; the built in provider counts as a provider that
failed with "not available".

**The cache.** The `geocode_cache` table holds one row per distinct lookup, keyed
by the SHA-256 of the normalised address (whitespace collapsed, case ignored), the
country bias and the language, separated so text cannot slide from one field into
the next. A row holds the answer and the provider that gave it, and expires after
`GEOCODE_CACHE_DAYS` (30) for `found`, one day for `not_found`. Failures are never
cached. The address itself is not stored, only its hash and the provider's label.
A repeated lookup is served from the row with no provider call. A database error
only means a lookup goes to the provider.

**The rate limit.** A provider may declare the least time between two calls to it
in its manifest, `[slots.min_interval_ms]` with the slot id as the key (at most one
hour). The service enforces it per server, per provider: calls start at least that
far apart, and a call that would wait more than two seconds for its turn is a
failed attempt for that provider, which is never called, so a burst degrades to
fewer points rather than to a stuck save. With several servers the limit holds on
each, so a vendor limit shared across a fleet is the operator's to divide.

**Privacy.** The address leaves the site for the vendor of the provider the
operator chose, which is why the choice is the operator's alone and the default
sends nothing. The address is not logged. Operators: [deployment/geocoding.md](../deployment/geocoding.md).
The plugin that ships with it is `trovato_geo_nominatim`, tested against a mock on
`127.0.0.1`; `crates/kernel/tests/geo_slot_test.rs` is the contract suite, run
against the built in provider and the plugin.

## The text translate slot, built in

`text.translate`, mode `one`, setting `SLOT_TEXT_TRANSLATE` (`builtin` by
default), tap `tap_slot_text_translate`. An editor on the translation form
(`/admin/content/{id}/translate/{lang}`) presses "Prefill with machine
translation" and the chosen provider translates the item's text for them to
review and save. Nothing is translated or published without an editor.

**The contract.** The request carries `"v": 1`, the source and target language
codes and an ordered list of texts, each with a `format` of `plain` or `html`.
The answer is `{"result":"translated","texts":[...]}`, one string per text in
the same order, or `{"result":"error","message":...}`. A request holds at most 50
texts and 128 KiB; a larger item is sent in batches. In an `html` text the tags
and attributes stay as given and only the text between them is translated. The
types are `TextTranslateRequest` and `TextTranslateResponse` in the SDK.

**The failure rule** is `services::text_translate::translate`. The slot is
`one`, so nothing falls over. A provider error, a trap, unreadable output or an
answer of the wrong length is a failure of the whole request: the form shows an
error, keeps what the editor had, and nothing is filled from part of an answer.

**The built in provider is the AI provider.** It is available when an AI
provider with a chat model is configured and enabled; otherwise the action is
hidden. It sends one request per batch through `AiProviderService::chat_once`,
attributed to the editor (so their token budget is charged, usage source
`translate`), with a system prompt that asks for only a JSON array of strings,
the same length and order as the input, and parses the answer strictly. It sets
no temperature. It asks for `use ai` besides `translate content`; a plugin
provider asks for `translate content` only. This does not make the AI provider a
slot (see "Decided against"): the translation action is the slot, and its built
in provider happens to use the AI send path.

**Forbidden host interfaces:** `db` and `mail`. A translator is handed the texts
and needs nothing else of the kernel.

**The AI switch.** Translation counts as the `generation` AI feature: with it, or
all AI, switched off at `/admin/system/ai`, the built in provider is not
available, the action is hidden, and `chat_once` refuses a post. A plugin
provider is not the AI send path and is not affected.

**What reaches a provider.** Only the title and the `Text` and `TextLong` fields
of the item as the editor may see it (`load_for_view_filtered`: the item
decision and the field tier). Text formats are reapplied on save: a `TextLong`
translation is stored with its original's format, through the same parse an
edit goes through, so the format's filter runs when it is shown.

**Privacy.** Item text goes to the site's AI provider, or to the vendor behind
the plugin the operator chose. With the built in provider, leaving the AI
provider unconfigured, or not granting `use ai`, keeps item text on the site;
with a plugin chosen, only withholding `translate content` or returning the
setting to `builtin` does.

**What the editor sees.** A note on the prefilled form names the provider and
model; the saved translation carries one flag (`item_revision.ai_generated`
of its version, `machine_draft` in the view `item_translation`) that the translation screen shows.

The fixture provider is `plugins/test_text_translate`; the suite is
`crates/kernel/tests/text_translate_slot_test.rs`. No vendor plugin ships.

## The file scan slot

`file.scan`, `all`, setting `SLOT_FILE_SCAN` (default `builtin`), tap
`tap_slot_file_scan`. A provider must not declare the `db` or `mail` host
interface: it is handed a file and answers a verdict. The one call is
`FileService::scan` (`file/service.rs`), made inside `FileService::store` after
metadata stripping and the size check, on the bytes that will be stored, and
before the storage write, so no file is visible before its scan is done. Every
path into storage goes through it: `/file/upload`, the block editor upload, a
plugin's multipart route, config import (`store_within_ceiling`) and `trovato
import`, which registers files already in the store and calls the same
`FileService::scan` before the row is written (its audit event names no actor). The
config CLI loads no plugins, so with a plugin scanner chosen it refuses every file it
would store: import through the server instead.

**The contract.** The provider's manifest declares what it needs:
`[slots.input] "file.scan" = "bytes"` or `"hash"` (the default). The request is
`{"v": 1, "sha256", "size", "content_type", "filename", "bytes"?}`: the SHA-256 of
the bytes that will be stored (lower case hex), their size, the declared type,
the name, and `bytes` (base64) only for a `bytes` provider and only for a file
within `FILE_SCAN_MAX_BYTES`. The answer is discriminated by `result`: `clean`;
`infected` with a `signature`; `error` with a `message`. The SDK has the typed
`FileScanRequest` and `FileScanResponse`.

**The fold.** Every listed provider is asked (`slots::ask_all`). Any `infected`
refuses the file, whatever the others said. Otherwise any error (the provider's
own `error`, a trap, a timeout, unreadable output) follows `FILE_SCAN_ON_ERROR`:
`refuse` (the default) refuses the file; `accept` stores it with the verdict
`error`. Otherwise the file is `clean`. The built in provider answers `clean`
without a call: with only it chosen nothing changes and no limit applies.

**The byte limit.** A plugin gets one request of at most 8 MiB
(`PLUGIN_IO_MAX_BYTES`) and 64 MiB of memory, and bytes travel as base64, a third
larger. `FILE_SCAN_MAX_BYTES` (default 5 MiB) is therefore refused at startup above
6,242,304 bytes (8 MiB less 64 KiB for the JSON, times three quarters), or less when
`PLUGIN_LIMIT_MEMORY_BYTES` is lowered (an eighth of it), with that
number in the message. A file over the limit follows `FILE_SCAN_OVERSIZE`: `refuse`
(the default) refuses it with a message naming the setting; `hash_only` asks only
the `hash` providers, and refuses the file when there are none.

**The record.** `file_managed.scan_verdict` (`clean`, or `error` for an accepted
scanner error) and `scan_provider` (the providers actually asked, as written in the
setting) are set on every stored file; both are null for a file stored before the
slot existed. A refused upload is a `file.upload_refused` security audit event
with the file name, hash, size, reason, provider and signature, never the bytes.
The refusal reaches the user as an upload error the forms already show: 422 for
malware, 503 when it could not be scanned, 413 for a file over the byte limit
under `refuse`.

**Privacy.** A `bytes` provider receives the whole file, so the choice is the
operator's alone and the default sends nothing. Bytes are not logged. A `hash`
provider receives the hash, the size, the type and the name. There is no
rescanning of stored files and no quarantine.

## The human check slot

`form.human_check`, mode `one`, setting `SLOT_FORM_HUMAN_CHECK` (`builtin` by
default), tap `tap_slot_form_human_check`. The built in provider describes
nothing and passes everything: with it no form changes, and the policy is byte
for byte what it was.

**Which forms.** A form is marked when its id is in
`services::human_check::DEFAULT_FORMS` (`comment_form`, `user_register`,
`user_password_reset_request`, `trovato_contact_message`), or, when the
operator sets `HUMAN_CHECK_FORMS` (comma separated form ids), in that list
instead; a value naming no form id (commas only) refuses to start. Only an
anonymous viewer is challenged; a signed in viewer never is, on a page or in a
JSON request, whose viewer is its session's.
Sign in (`user_login`) is left out by default: its lockout already limits
guessing, and a check there would stand in front of everyone signing in. An
operator who wants it adds it to `HUMAN_CHECK_FORMS`. Anonymous visitors cannot
comment on this kernel today, so `comment_form` is on the list for the day they
can, and is never challenged now.

**The contract.** One tap, a JSON request with `"v": 1` and an `op`; the SDK
types are `HumanCheckRequest`, `HumanCheckDescription` and `HumanCheckVerdict`.

- `{"v":1,"op":"describe"}` answers `{"script", "element": {"tag",
  "attributes"}, "token_field", "csp": {"script_src", "frame_src",
  "connect_src"}}`.
- `{"v":1,"op":"verify","token","client_address","form_id"}` answers
  `{"result": "pass" | "fail" | "error", "message"}`.

**The description rules** (`services::human_check::validate`). `script` is one
`https` URL with a host and no user. `element.tag` is `div`, and its attributes
are `class` and `data-*` (lowercase letters, digits and dashes) only, at most
16, each value at most 512 bytes with no control character. `token_field` is 1
to 64 of `[A-Za-z0-9_-]` and does not start with `_`, the kernel's own fields.
It must also name no element of the form it is read from: the kernel keeps the
base name of every element a marked form holds (passwords included) with the
form's state, and a token field among them refuses the submission without
reading the field, so a provider is never handed a password or another input.
The JSON requests read the token only from the body fields the request does
not read itself. `human_check` is the widget's name and is reserved on a marked
form: a form that holds an element of that name keeps it, gets no widget and
refuses every anonymous submission, logged at error level.
Every CSP source is a bare `https://host[:port]` origin: never
`'unsafe-inline'`, a wildcard, a scheme alone or a path; at most 8 a directive.
A description that breaks any rule is refused whole, logged, and the form fails
closed: it shows "The human check is not available right now" where the widget
would be, and refuses every anonymous submission.

**Rendering.** `FormService::build` adds the widget after every
`tap_form_alter` has run, so no alteration can remove or change it, and takes
out first any human check element a plugin put on a form. It is a kernel
element (`ElementType::HumanCheck`), weighted just above the form's first
button, rendered by `templates/form/human_check.html`: the validated `div` and
one `<script src=... async defer>`. The script is not one of the pinned
libraries of `form::assets`, and carries no integrity hash, because a challenge
vendor changes it without notice. No inline script, style or handler. The
description is cached per site for 60 seconds; saving one of the provider
plugin's own variables drops the cache on that server at once
(`site_config::bump_for_key`, the one place
every `site_config` write passes), and another server sees it when its copy
expires.

**Verification and the failure rule** (`HumanCheck::verify`). For a marked
form and an anonymous viewer, `FormService::process` reads the token by
`token_field` from the raw posted form (the provider's script adds that field
in the browser, so it is never a rendered input) and asks `verify` once per
submission, after the CSRF token and the saved form state and before
`tap_form_validate` and any submit handler. Every route that takes such a form
goes through `process`, directly or through `admin_form::check_as`. The JSON
requests that stand for a marked form (`/user/register/json`, the JSON
password reset request, the JSON set-password request when `user_password_reset`
is marked, `/user/login/json` when `user_login` is marked) ask the
same check through `FormService::human_check_values`, with the token in the
body under `token_field`. Only `pass` lets the submission go on. A missing or
empty token is refused with "Complete the human check before sending the
form."; `fail` with the provider's message, at most 200 characters, control
characters dropped and escaped by the template; everything else (`error`, a
refused description, a trap, a timeout, an unreadable answer) with "The human
check could not be completed. Please try again." The refusal is shown beside
the widget and no plugin hears of the submission. The slot is `one`, so nothing
falls over.

**The policy.** At startup, after the plugins load and the choice is resolved,
the kernel asks the provider to `describe` once and adds its validated sources
to `script-src`, `frame-src` (created as `'self'` plus them, since the default
policy has none) and `connect-src` of the resolved `SecurityHeaders`, through
`SecurityHeaders::with_sources`, the one function any later kernel feature that
adds sources calls too. A provider whose sources change needs a restart. A
description refused at startup adds nothing.

**Forbidden host interfaces:** `db` and `mail`. A provider is handed a token
and answers a verdict; it reaches its vendor over `http`.

The fixture provider is `plugins/test_human_check`, which verifies against a
mock on `127.0.0.1`. The provider that ships is `trovato_captcha`, Cloudflare
Turnstile ([docs/plugins/captcha.md](../plugins/captcha.md)). One contract suite,
`crates/kernel/tests/human_check_slot_test.rs`, runs against both.
The operator's page is
[docs/deployment/human-check-slot.md](../deployment/human-check-slot.md).

## Planned slots

Next:

- `comment.verdict` (`all`): every listed provider scores a comment and the slot
  folds the verdicts.

Candidates, none built yet:

- `privacy.consent` (`one`): the consent banner and the scripts it gates,
  described as data like the human check. Waiting: the research in
  [privacy-and-consent.md](privacy-and-consent.md) found no requirement for an
  outside consent manager, and a slot is chosen for the whole install while a
  banner provider would be per site, so the built in banner comes first and
  this slot is designed when a site needs a certified consent manager.
- `media.embed` (`chain`): resolving remote media beyond the built in providers.

## Decided against

- **Plugins overriding or wrapping any kernel service.** It puts untrusted code on
  the security path; every use would be a WebAssembly call on a hot path;
  transactions cannot cross the boundary; and every internal signature would
  become public API.
- **The AI provider as a slot.** The provider registry already speaks the vendor
  protocols natively, and chat streams, which a tap cannot carry.
- **Sign in with outside accounts.** That is a list the visitor picks from, to be
  built separately.
- **Payments.** They need a ledger first.
- **SMS as a second factor.** It can be intercepted; authenticator codes and
  passkeys exist.
