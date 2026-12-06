# Provider slots

A slot is a named place where the kernel lets plugins stand in for one of its
backends. The kernel names the slot, fixes its contract and its mode; the
built in backend is a provider behind that same contract; a plugin offers to
fill the slot in its manifest; and only the operator chooses which providers
take part, and in what order. This page is the runway for every slot after the
first. The first is `mail.transport`.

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
- **The offer**, in the plugin manifest: `[slots] provides = ["mail.transport"]`.
  The plugin must implement the slot's tap, and must not declare a host
  interface the slot forbids. Both are checked when the manifest loads.
- **The check at startup**, after plugins load: every non built in provider named
  must be installed, enabled, offer the slot and implement its tap, or the server
  refuses to start, naming the slot, the plugin and the reason.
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
in slot; the first real slot to use it is `comment.verdict`.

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
   `forbidden_interfaces`, and `default_from` (the slot whose choice this one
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
4. Write the shared contract test suite once and run it against the built in
   provider and against the example plugin (`crates/kernel/tests/mail_slot_test.rs`,
   `contract_suite`, is the model). `slots_test.rs` is the model for the startup
   refusal and the disable guard.
5. Write the failure rule: which failures fall over, which stop, which retry, with
   `slots::run_chain` (or `ask_all` for an `all` slot) as the helper. State it in
   the WIT comment and the SDK docs, and test each branch.
6. Name the host interfaces a provider must not declare.
7. Document the setting in `.env.example`, `INSTALL.md` and the deployment page.
8. Ship one example plugin and a page for it, and add it to
   `scripts/ci-build-plugins.sh`.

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
model; the saved translation carries one flag (`item_translation.machine_draft`,
a column of `trovato_content_translation`) that the translation screen shows.

The fixture provider is `plugins/test_text_translate`; the suite is
`crates/kernel/tests/text_translate_slot_test.rs`. No vendor plugin ships.

## Planned slots

Next:

- `comment.verdict` (`all`): every listed provider scores a comment and the slot
  folds the verdicts.
- `form.human_check` (`one`): the check a form shows and verifies.

Candidates, none built yet:

- `message.send` (`chain`): SMS and chat notifications.
- `geo.geocode` (`chain`): address to coordinates, results cached.
- `file.scan` (`all`): malware scanning on upload; any "infected" refuses.
- `privacy.consent` (`one`): the consent banner and the scripts it gates,
  described as data like the human check.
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
