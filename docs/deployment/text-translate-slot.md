# Machine translation for editors

An editor translating an item can press "Prefill with machine translation" on
the translation form. The title and the `Text` and `TextLong` fields of the
item, as that editor may see them, are translated into the form's language and
put in the form's boxes. Nothing is saved, published or translated on its own:
the editor reviews the draft and presses Save translation. A translation saved
this way is marked as having started from a machine draft.

## Choosing the provider

`text.translate` is a provider slot (see [docs/design/slots.md](../design/slots.md))
with one provider.

| Setting | Default | Meaning |
|---|---|---|
| `SLOT_TEXT_TRANSLATE` | `builtin` | `builtin` is the site's AI provider; `plugin:<machine name>` is a plugin that offers `text.translate`. |

With `builtin`:

- an AI provider with a chat model must be configured and enabled
  (`/admin/config/ai`); without one the button is not shown;
- the editor needs `translate content` and `use ai`;
- each request is sent through the AI send path as the editor, so it counts
  against the editor's token budget (usage source `translate`) and the
  provider's rate limit and circuit breaker apply.

With a plugin, the plugin must be installed, enabled, offer the slot and
implement `tap_slot_text_translate`, or the server refuses to start. The editor
needs `translate content` only; the plugin's own vendor is responsible for its
limits. A plugin may not declare the `db` or `mail` host interface. An enabled
plugin refused for its name ([plugin names](../plugin-development.md#plugin-names))
stops no start; the slot does not work until that is put right.

## Privacy

Item text leaves the site when an editor presses the button: to the AI provider
the site is configured with, or to the vendor behind the chosen plugin. Only the
text the editor may see is sent (an item they may not view is never sent, and a
field the field access rules hide from them is left out). With the built in provider, leave the AI
provider unconfigured, or remove `use ai` from editor roles, to turn the action
off. With a plugin chosen, those do not apply (the plugin is not the AI
provider): remove `translate content` from the roles that should not send text
out, or set `SLOT_TEXT_TRANSLATE` back to `builtin`.

## Requests and limits

A request holds at most 50 texts and 128 KiB; a larger item is sent in several
requests, in order. Any failure (a provider error, an answer that is not a JSON
array of the same length) shows an error on the form and fills nothing: the
form is never filled from part of an answer.

## For plugin authors

The contract is in `crates/wit/kernel.wit` (`tap-slot-text-translate`) and
`trovato_sdk::types` (`TextTranslateRequest`, `TextTranslateResponse`). The
fixture `plugins/test_text_translate` is the smallest example.
