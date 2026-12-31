# Spam moderation

The `trovato_spam` plugin asks an AI provider whether each new comment is spam,
in the background, and acts on the answer: it publishes a comment waiting for
review, leaves it for a human, or marks it as spam. A site that takes comments
from the public wants it so that a moderator reviews only the comments the
classifier was unsure about.

**On by default:** yes. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_spam` / `trovato plugin disable trovato_spam`.
It needs `trovato_comments`.

## Configuring it

The plugin has no settings of its own. It needs two things the kernel provides:

- **An AI provider for chat.** Add one at **System, AI providers**
  (`/admin/system/ai-providers`) and make it the default for the **Chat**
  operation. The classification is one short chat request: a system prompt, the
  comment's subject and body, the text of the fields the site added to its
  comments, and room for a one word answer. It sets no temperature, so it works
  with providers that refuse one. [Part 9](../tutorial/part-09-ai-and-search.md#step-2-ai-providers)
  of the tutorial walks through adding a provider and its key.
- **The status new comments get.** Set **New comments** in **Comment settings**,
  below the list at **Content, Comments** (`/admin/content/comments`), to
  **Hold for review** if you
  want the classifier to decide what is published. With new comments published
  at once, the plugin can still take spam down after the fact.

Turning AI off for the site (`trovato ai off`) stops classification too: each
job then finishes at once, as below.

## What it does with a verdict

- `publish`: a comment waiting for review is published. A comment a moderator
  already decided on is left alone.
- `hold`: nothing changes; the comment waits for a human.
- `spam`: a waiting or published comment is marked as spam. The row is kept,
  so a moderator can restore it.

A verdict applies only to the comment as it was judged: one edited or moderated
in the meantime keeps its status and waits for a person.

Of the fields a site adds to its comments, those every visitor is shown are
judged with the rest. **A field limited to some roles is not judged**: its text is
not sent to the provider, so an advertisement in it is for the people who may see
the field to find. The same goes for a link to an item a visitor may not open:
neither its text nor its address is sent. A link to an item they may open is sent as
the page shows it: with its own text, or, when it has none, with the title of the item
in the item's own language. This holds for a link to an item picked as one. An address
that was typed, `/item/<id>` too, is sent as typed. A field that points at another item
or a tag has no text, and is not sent.

A long comment is cut before it is judged: the provider reads the first 1,000 bytes
of the subject, the first 4,000 of the body, the first 1,000 of each field and at
most 8,000 bytes of all the fields together, their names included. A plain Latin
letter is one byte, a letter with an accent is mostly two, and a character of many
other scripts is three, so of a text in Japanese about a third as many characters are
read. No character is cut in half. What comes after is not judged.

Every decision is written to the site log (**Reports, Recent log messages**),
so a false positive can be found later.

## Permissions

The plugin defines none. The classification runs as the site's background
account, which the plugin's manifest authorizes to make AI calls
(`ai_background`) and to read and save items (`item_background`). The plugin
gives that account's role, `system`, the permission `administer comments`, which
the verdict needs; without it no verdict is applied.

## With nothing configured

With no AI provider, nothing classifies the comment. Each new comment still gets
one classification job, which finishes at once: the comment keeps the status the
site gives new comments, one line saying no AI provider is configured is written
to the log, and the job is removed. Nothing is retried and nothing reaches the
dead letter queue, so moderation works exactly as it does with the plugin off.

When a provider is configured but fails (unreachable, refusing, or answering
something that is not a verdict), the job is retried with backoff and, if the
provider stays down, dead lettered. The comment does not move in the meantime.

## More

- [Comments](comments.md): the comment settings and the moderation queue.
- [Part 6](../tutorial/part-06-community.md) of the tutorial: comments and
  moderation on a working site.
