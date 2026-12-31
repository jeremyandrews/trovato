# Known issues

<!-- version:begin -->
This page lists the known problems and missing features in Trovato 0.108.0.
<!-- version:end -->
[ROADMAP.md](ROADMAP.md) says what comes next, and [docs/BACKLOG.md](docs/BACKLOG.md) has more detail, including problems too small to list here.

## Security

### There has been no outside security review

All of Trovato's security audits so far were done in-house, and the fixes that came out of them have only been checked by the person who made them. If you'd like to review the code yourself, start with [the review brief](docs/security/REVIEW-BRIEF.md), written for 0.104.0.

### A plugin can't hide a published item

Trovato doesn't ask plugins before it shows a published item (a page, an article or any other piece of content). A plugin can restrict who sees an unpublished item, and who can edit or delete a published one, but it can't stop anyone with the `access content` permission from viewing a published item. By default, every visitor has that permission.

To keep an item private, leave it unpublished, or put it in a private group and in no other group. Trovato itself hides a private group's items from everyone outside the group except administrators and roles with the `bypass group access` permission, as long as the group's type governs viewing, which it does by default. [docs/groups.md](docs/groups.md) explains how groups work.

### A plugin's database migrations aren't sandboxed

Trovato limits which tables a running plugin can reach, but the SQL migration files that come with a plugin run with Trovato's own database access. They can read or change anything Trovato can, including accounts and permissions. If you don't trust a plugin, read them before you copy it into place, because Trovato can run them the next time it starts. Read any new ones before you update it.

## Upgrades

### Database upgrades can't be undone

Upgrades change the database, so make a backup before every one. Once you upgrade to 0.105.0, 0.106.0, 0.107.0 or 0.108.0, the version you came from can't run on that database, so going back means restoring the backup. [UPGRADING.md](UPGRADING.md) covers each release.

### An upgrade can break a plugin

Version 0.107.0 removed two taps (the functions in a plugin that Trovato calls), `tap_api` and `tap_assistant_tool`, and plugins that used them stopped loading. Version 0.108.0 dropped some database tables and columns that a plugin may use, and put limits on which pages a plugin can serve and what a plugin can change in Trovato's forms. We don't plan to remove any more taps before 1.0, but no automated check enforces that. Before you upgrade, look in [UPGRADING.md](UPGRADING.md) for anything your plugins use.

## Plugins

### There is no plugin registry

Plugins have no central listing and no package format, so you can't install one from a URL. Copy the plugin's directory, with its compiled `<name>.wasm` file, into a directory listed in the `PLUGINS_DIR` environment variable (`./plugins` by default). Then run `trovato plugin install <name>`, which also enables it, and restart Trovato.

### Enabling or disabling a plugin takes a restart

Trovato loads plugins when it starts. If you enable one at `/admin/plugins`, its database tables are created right away, but its pages and permissions don't appear until you restart Trovato on every server. If you disable one, most of it keeps running until you restart. The exception is a hosted network (many sites served by one Trovato installation). There, you can switch a loaded plugin on or off for one site without a restart, if you've allowed that with `trovato plugin policy`.

### Five taps do nothing

A plugin can declare these taps, but Trovato never calls them: `tap_theme`, `tap_preprocess_item`, `tap_item_view_alter`, `tap_ai_request` and `tap_chat_actions`. That means a plugin can't use `tap_ai_request` to block AI requests, or `tap_theme` to change how the site looks. It can still draw its own page in the site's theme by setting `theme` on its `tap_page` response.

### Template changes take a restart

Trovato reads its templates once, when it starts, so restart it after you edit one. This applies in development too.

## Administration

### Some settings have no admin screen

The table lists the main ones. To change one, put its YAML file in an empty directory and run `trovato config import <directory>`. To start from your current setting, export the site to a different directory with `trovato config export <directory>` and copy that one file into the empty directory. Don't import the whole export. It includes the site's content, so importing it would undo any edits made since.

| Setting | File |
|---|---|
| Lenses: how an item's fields are laid out | `lens.{item_type}.{lens}.yml` |
| [Vote kinds](docs/votes.md), such as stars or reactions | `vote_kind.{name}.yml` |
| [Moderation workflows](docs/design/moderation-workflows.md): the states an item goes through, such as draft and published (one file holds all the workflows) | `variable.moderation.workflows.yml` |
| [Stage workflow](docs/design/stage-workflow.md): who may move items between stages | `variable.workflow.editorial.yml` |
| How many approved comments someone needs before their new ones skip review, on a site that holds comments for review | `variable.comment_trust_threshold.yml` |
| [Rules for filling in fields with AI](docs/design/ai-integration.md) | `variable.plugin.trovato_ai.field_rules.yml` |

If the export doesn't have the file, the setting has never been changed and you'll need to write the file yourself. The links in the table show the format. The docs have no example lens file yet. [docs/design/display.md](docs/design/display.md) describes the fields, groups and layout that go in one, and the file also needs `item_type` and `lens` keys that match its name. The comment setting takes two lines:

```yaml
key: comment_trust_threshold
value: 5
```

### Interface translations are imported from the command line

To translate Trovato's own buttons and messages, run `trovato locale import --language <lang> <file.po>`. There is no admin screen for it. [docs/plugins/locale.md](docs/plugins/locale.md) has the details.

## Search

### Semantic search slows down as a site grows

The optional `trovato_semantic` plugin searches by meaning, and each search compares your query with every item the plugin has indexed. We haven't measured how big a site has to be before that gets slow. A search that takes more than 30 seconds returns no results, even when there are matches. Keyword search isn't affected.

## Images

- When Trovato crops an image, it always keeps the center. You can't choose which part to keep.
- Resized images saved as WebP are lossless, so photos usually come out larger than they would as JPEGs. The built-in image sets only make WebP copies of WebP originals.
- On item pages and in a theme's post lists, a browser may download a larger image than it needs.
- Resized images made by 0.107.0 or earlier stay on disk after you upgrade, until the original is replaced or deleted.
