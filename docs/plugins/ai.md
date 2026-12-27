# AI content tools

The `trovato_ai` plugin brings the site's AI providers into editing. It adds an
**AI Assist** button to the text fields of item forms, which rewrites, expands,
shortens, translates or changes the tone of a field's text. It also runs field
rules: when an item is saved, a rule can ask the AI to fill one field from
another, for example a summary from a description.

**On by default:** yes. The default applies only when a site first discovers the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_ai` / `trovato plugin disable trovato_ai`.

## Configuring it

The plugin has no settings screen of its own. It declares a menu entry at
`/admin/config/ai`, but nothing serves that address: it answers 404. The AI it
uses is set up on the kernel's AI screens, all under **Extend**:

- **AI providers** (`/admin/system/ai-providers`): the services the site may
  call, their models, and which one does chat. AI Assist and field rules both
  use the chat provider. A key is stored encrypted
  or named by environment variable, never both.
- **AI budgets** (`/admin/system/ai-budgets`): how much AI each role and person
  may use.
- **AI on and off** (`/admin/system/ai`): turn all AI, or one feature, off. While
  `generation` is off the AI Assist buttons are taken off the forms. The same
  switch is `trovato ai off`, `trovato ai on` and `trovato ai status`, and an
  operator can force it with the `TROVATO_AI` environment variable.

Field rules are the plugin variable `field_rules`. There is no screen for them:
you load them with `trovato config import`, from a file named
`variable.plugin.trovato_ai.field_rules.yml`. Each rule names an `item_type`, a
`source_field`, a `target_field` and a `prompt` with `{field_name}`
placeholders, plus an optional `behavior` (`fill_if_empty`, the default, or
`always_update`; `suggest` does nothing yet) and `weight` (lower runs first).
The `trigger` key is read but not acted on: a rule runs on every save. A value
that does not parse is logged as a warning and ignored.

## Permissions

- `use ai`: field rules run only on saves made by someone holding it; AI Assist also needs it.
- `use ai chat`: shows the AI Assist buttons on item forms.
- `use ai embeddings`: declared for semantic search embeddings; this plugin does not check it.
- `use ai image generation`: declared; nothing in this plugin generates images.
- `configure ai`: opens the providers, chat, assistant and on and off screens.
- `view ai usage`: opens the AI budgets screen and usage figures.

## With nothing configured

With no field rules, a save is left exactly as the editor made it. With no AI
provider, the AI Assist buttons still appear for holders of `use ai chat`, and
clicking one answers that AI is not available (the kernel answers 503, "No AI
provider configured for chat"). If you have loaded field rules but no provider
is set up, each rule's request fails with error code `-20` (`ERR_AI_NO_PROVIDER`),
the plugin logs a warning naming the item type and target field, and the item is
saved without the AI text. While AI is turned off, field rules are skipped with
one info line in the log.

The plugin also answers `tap_chat_actions`, but the kernel never calls that tap,
so those actions do nothing.

## More

- [Part 9: Search and AI](../tutorial/part-09-ai-and-search.md#step-4-ai-in-the-site) walks through AI Assist, and [what each feature does with no key](../tutorial/part-09-ai-and-search.md#step-6-with-no-key).
- [AI integration](../design/ai-integration.md#the-trovato_ai-plugin) has the field rule format with an example file.
