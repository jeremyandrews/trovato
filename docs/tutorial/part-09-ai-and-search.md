# Part 9: Search and AI

Visitors have searched Ritrovo since Part 2. Now you see how that search works
and tune it, then turn to AI: editors get help writing on the edit
form, members can ask the site a question, and visitors can find conferences
like one they already know. AI is the one feature that costs money each time it
runs, so before anything calls a model you check that every role has a budget,
and you make sure the site sends nothing to a provider while you have no key. You can
follow the whole part without a key; where a key changes what you see, the text
says so.

| | |
| :- | :- |
| You need | Part 8 finished. Optional: an Anthropic API key, an OpenAI API key, or both |
| Kernel | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` |
| Time | about 30 minutes, plus 3 minutes to build the MCP server if you want it |

## Step 1: Search

Open <http://localhost:3000/search?q=rust>, signed in or not.

![Search results for "rust"](images/part-09/search-results.png)

On the test site the page said `5 results for "rust"`: Trieste Rust Day 2027,
the conference you added in Part 5, then RustConf 2027, RustLab Firenze 2026,
EuroRust 2027 and the About Ritrovo page. The API, below, ranks RustLab above
RustConf. Yours depends on which conferences are Live today.

The administrator gets the same results, although dozens of conferences on
Incoming have "rust" in their name. Search shows what is on Live. The one
exception is a holder of the `use stages` permission who has switched their
session to another stage: they see that stage, with Live beneath it.

### Who may search

`/search` and the JSON search ask for the `search content` permission. Ritrovo
grants it to the anonymous user and to each of its own roles, so visitors
search. A role without it gets `You are not allowed to search this site.` on
`/search`, and the API answers 403 to a signed-in member and 401 to a visitor.

The API gives the same results as JSON, ten a page and at most 50:

```bash
curl -s 'http://localhost:3000/api/v1/search?q=rust'
```

```text
{"data":[{"id":"1b212fc5-...","type":"conference","title":"Trieste Rust Day 2027","rank":0.75990885,"snippet":"Trieste <mark>Rust</mark> Day 2027 ","url":"/item/1b21..."}...
```

### Two layers

- **The server search** runs in Postgres, over a search vector the kernel keeps
  for every item. It answers `/search` and `/api/v1/search`, applies the viewer's
  stages and permissions, and ranks by field weight.
- **The browser layer** is a Pagefind index the kernel builds itself, at each
  cron run, into the first `STATIC_DIR` entry: `/var/lib/ritrovo/index/pagefind`,
  on the `ritrovo-index` volume from Part 2. The search page loads it from
  `/static/pagefind/` and searches as you type. A change reaches it at the next
  cron run, within 300 seconds now.

Both layers read an item's own title and fields, not its translations. A word
that is only in Part 7's Italian translation, such as `Parigi`, finds nothing.
The server search stems every item as English, whatever its language, so it
finds Italian text stored on an item only by its exact words. The browser layer
stems an item in the item's own language.

The Pagefind index is a set of static files, so anyone can download it whatever
the `search content` permission says. The kernel puts in it only what an
anonymous visitor may see.

To have the kernel rebuild the browser index from scratch:

```bash
docker exec ritrovo-kernel ./trovato search rebuild
```

```text
A full search index rebuild will run at the next cron run (if the trovato_search plugin is installed).
```

Within 300 seconds, `docker logs ritrovo-kernel` shows `search index: full
build reason=a full rebuild was requested`.

### Field weights

Go to **Structure > Content types**, click **Manage fields of Conference**, then
**Search config** (`/admin/structure/types/conference/search`).

![Search configuration for the conference type, with each field's weight](images/part-09/field-weights.png)

Each text field (Text or TextLong) has a weight, from A (highest) to D. The
title is always A. Ritrovo sets **Description** (a Blocks field) to B and
**City** and **Country** to C, in its `search_field_config.*.yml` files.
Neither search layer reads a Blocks field without a weight; the B brings the
description in. Even then, both layers read only a plain string. A description
stored as blocks, from the block editor or from Ritrovo's seed files, has none,
and its words are not searched. Part 5's submission form saves the description
as a plain string, so Trieste Rust Day 2027's description is searched at B:
`paragraph` finds it. One more file weights `field_topic_names` at C: the
importer's cron writes the names of a conference's topics under that key, and
since it is not a declared field, the table does not show it. Every other text
field is searched at D, the default, and that includes **Editor Notes** and
**Source ID**. So a visitor's search can find a Live conference by words in its
editor notes, and the browser layer can quote them in its excerpt. Write
nothing there you would not publish. Dates, booleans, files and the speakers reference are not
text and are not searched.

To weight a field that has none, choose it under **Weight a field**, pick B, C
or D, and click **Set weight**. To change a weight, first click **Remove the
weight of** that field in the table. Existing items
pick up the new weight at the next cron run; click **Reindex all content** to
have them do so now. The checkboxes at the top take the type
out of search, or its comments. A comment type has no such page: every word of a comment counts
the same, and a search finds the item it is on.

### What people search for

**Reports > Search report** (`/admin/reports/search`) shows the searches of the
last 7, 30 or 90 days, the top queries, and the ones that found nothing. It
stores a count per day and not who searched, strips email addresses and long
numbers, and holds the last 90 days.
Searches in the browser layer are counted too.

![The search report: top queries, and the queries that found nothing](images/part-09/search-report.png)

**Configuration > Search settings** (`/admin/config/search`) tunes ranking:
recency, boosts per type and priority pages. Its **AI stages** (query expansion,
an AI summary above the results, follow-up questions) are all off in Ritrovo.
Each one calls the chat provider on a search. Leave them off for now; the
server refuses a stage that is off, and does not only hide it.

## Step 2: AI providers

Go to **Extend > AI providers** (`/admin/system/ai-providers`).

Ritrovo's configuration from Part 2 set up two providers: Anthropic for chat,
with `claude-haiku-5-5`, and OpenAI for embeddings, with
`text-embedding-3-small`. The **API Key** column shows
`RITROVO_ANTHROPIC_API_KEY (not set)` and `RITROVO_OPENAI_API_KEY (not set)`.
That is the name of an environment variable, not a key. Ritrovo's
`demo/config/variable.ai_providers.yml` says why:

```yaml
# NO KEY IS HERE, OR ANYWHERE IN THIS REPOSITORY. `api_key_env` is the NAME of
# an environment variable the kernel reads when it makes a call, and the value
# is never stored. docker-compose.demo.yml passes both through to the kernel,
```

So the key is in neither the database nor a config export. Your containers do
not use that compose file; "Adding a key", below, puts the variables in your
kernel's environment.

### What the site sends with no key

Part 8 showed the site log filling with 401s from the embedding provider. Both
providers are **Enabled**, as Ritrovo ships them, and the kernel calls an
enabled provider whether or not its key is set. Every item you saved through the
kernel since Part 2 queued a job that asks OpenAI for the item's embedding: a
list of numbers that places the item's text by meaning, so that similar texts
sit close together. Cron sends the item's text, gets a 401, and tries again
later, up to five times for each save. To see only these rows, go to **Reports
> Recent log messages**, type `AI provider` in **Message contains**, and click
**Filter**:

![The site log filtered to AI provider failures](images/part-09/site-log-ai.png)

It costs nothing, since the provider refuses the request. But your content
leaves the site, to a provider you have no account with, and the log fills.
Until you have a key, turn both providers off:

1. Click **Edit Anthropic**, uncheck **Enabled**, and click **Save provider**.
   The list says `Done: Provider "Anthropic" has been updated.`
2. Do the same for **OpenAI**.

Both now show **Disabled**. The kernel never picks a disabled provider, so
every AI feature answers "not available" without a request leaving the site.
The site log still records each such answer, as a warning `Service
unavailable`. The kernel drops the embedding jobs already queued at their next
try, and logs nothing for them. The items stay waiting, and only the backfill in Step 4 queues them again.

![The AI providers screen: Anthropic and OpenAI, keys not set, both Disabled](images/part-09/ai-providers.png)

While the providers are off:

- **Default Providers**, below the list, offers only enabled providers. Do not
  click **Save defaults** now; leave chat on Anthropic and embeddings on OpenAI
  for when you turn them back on.
- Ritrovo's file sets `enabled: true`. If you import `demo/config` again, the
  providers are back on. So is everything else the set names: its role files
  list their permissions, so the import revokes the moderation permissions you
  granted in Part 4, and its `conference` type turns moderation off. Keep such
  changes in your own config set (Part 8) and import that.

### The Test button

Each provider has a **Test** button, **Test Anthropic** and **Test OpenAI**. It
asks the provider for its list of models, which costs nothing. With no key, the
**Connection Test Result** panel shows the provider's refusal:

```text
❌ HTTP 401 Unauthorized: {"type":"error","error":{"type":"authentication_error","message":"x-api-key header is required"},...
```

The test goes out even for a disabled provider, since you asked for it.

### Adding a key

When you have a key, add it to the env file from Part 8, by the variable name
the provider screen shows. Run these from inside your `ritrovo/` checkout, as
in Part 8. Add a line only for a key you have:

```bash
echo 'RITROVO_ANTHROPIC_API_KEY=sk-ant-...' >> ../ritrovo.env
echo 'RITROVO_OPENAI_API_KEY=sk-...' >> ../ritrovo.env
```

Never write `RITROVO_OPENAI_API_KEY=` with nothing after it. The kernel counts a
variable that is set as a key, even an empty one: the screen would say `(set)`,
and every call would go out with an empty key.

The environment is fixed when a container is created, so create the kernel
again with the `docker rm -f ritrovo-kernel` and `docker run` from Part 8,
Step 1, unchanged. The provider screen then says `(set)` for each key you added.
Edit that provider, check **Enabled**, save, and click **Test Anthropic** (or
**Test OpenAI**). A working key answers `✅ Connected successfully (HTTP 200
OK)`.

Never put a key in a file in the Ritrovo checkout, in a commit or in a config
set. The checkout is mounted into the container and Ritrovo's repository is
public.

## Step 3: Budgets

Before any member can spend money, check how much they may spend. Go to
**Extend > AI budgets** (`/admin/system/ai-budgets`).

![AI Token Budgets: the per-role grid for both providers](images/part-09/ai-budgets.png)

The top of the page is usage for the period: tokens and requests per provider,
and the top users, each with a **Details for** *name* link. Below it, **Budget
Configuration**:

- **Budget Period**: Daily, Weekly or Monthly.
- **Action When Limit Exceeded**: **Deny request**, or **Allow with warning**,
  which only logs.
- A grid, one row per provider and one column per role: the most tokens a member
  of that role may use in a period. `0` means unlimited. Blank means no budget
  for that role, with one exception: the `anonymous user` role, which reaches
  the AI search endpoints with no sign in at all. A blank cell for anonymous
  user gets a built in default cap, 100,000 tokens a period, instead of
  unlimited, so a site that never opens this screen still has a brake on
  anonymous spend. Put a value in, `0` included, to set your own.

Ritrovo's `demo/config/variable.ai_token_budgets.yml` filled it in:

```yaml
key: ai_token_budgets
value:
  period: daily
  action_on_limit: deny
  defaults:
    0193a5a0-0005-7000-8000-000000000001:
      authenticated: 20000
      editor: 100000
      publisher: 100000
```

and the same three lines for OpenAI, then a `plugin_defaults` line that caps
Ritrovo's translation drafts at 20,000 tokens a day. The grid has one column,
**authenticated user** (the role's label, which you may rename; the limit is kept
under its machine name, `authenticated`, the key in the lines above). It is the role every signed-in member holds without
being given it, so the 20,000 covers everyone who signs in, and an editor or
publisher gets the higher line. A
member gets the highest limit among their roles. The administrator is a flag on
the account, not a role, so your own calls count against the `authenticated`
line.

Give every role that can call AI a line, because a role with no line and no
`authenticated` line is unlimited, the anonymous user role aside (see above).
Never put `0` on a role unless you mean unlimited: a member of that role gets
no limit at all.

At the limit, in deny mode, the kernel refuses the call before it reaches the
provider.
In a test with a day's usage already past 20,000, AI Assist answered 429 and
the popover read:

```text
Rate limit exceeded for token_budget. Retry after 3600s.
```

The usage dashboard then listed that user with the tokens used, and their
**Details for** page takes a limit for one person, under **Per-User Overrides**,
blank to use the role's.

What the budget does not cover: embeddings. No budget limits them, because the
kernel makes them for itself. They are still logged, and with a key they count
in the per-provider usage totals, but not under any user. Ritrovo measured a
full embedding of its 5,698 items at under 0.013 USD, and a similar-conference
search at about two millionths of a dollar. The usage log estimates cost from
the prices in `variable.ai_pricing.yml`.

## Step 4: AI in the site

Each feature below needs the chat provider or the embedding provider. With the
providers off, each one answers that AI is not available, and no request leaves
the site.

### AI Assist on the edit form

Open any conference's edit form as `admin`. Next to the text fields is an **AI
Assist** button. Click it next to **Summary**: a popover offers **Rewrite**,
**Expand**, **Shorten**, **Translate** and **Adjust Tone**. Choose **Shorten**.

![The AI Assist popover saying AI is temporarily unavailable](images/part-09/ai-assist-unavailable.png)

With no provider, the popover reads `AI is temporarily unavailable`, with a
**Dismiss** button. With a key, it shows the shortened text.

The buttons are on every one-line and multi-line text field, including some
where they make no sense, such as the URL alias, the revision log message and
the source id. The Blocks description has none. AI Assist needs the `use ai` and
`use ai chat` permissions, and it counts against the `ai_assist` rate limit, 10
a minute.

### The Ask Ritrovo chat tile

Signed in, any public page has an **Ask Ritrovo** tile in the sidebar. A visitor
does not see it: Ritrovo's tile is for the `authenticated user` role, and not on
`/admin` pages. Type `Rust` and click **Send**.

![The Ask Ritrovo tile: "Rust" sent, and the answer "Error: AI is temporarily unavailable"](images/part-09/chat-tile.png)

With no provider it answers `Error: AI is temporarily unavailable`. With a key
the answer is drawn from the site's own Live conferences: the chat searches
first and gives the model the results. Its settings are at **Extend > AI chat**
(`/admin/system/ai-chat`): the system prompt, how many search results it uses,
the model's maximum tokens, how many turns of history it keeps, and
**Requests per hour per user**, 20 in Ritrovo.

### Teaching the AI your voice

Everything the chat tile and the assistants say starts from rules the kernel
keeps in front. The **AI chat** page (`/admin/system/ai-chat`) and the **AI
Assistant** page (`/admin/system/ai-assistant`) let an editor add to those
rules without being able to break them. There are three layers, and each one
sits below the one before it:

1. **The core prompt.** The rules every answer follows: use only the site's own
   content, say plainly when it does not know, never invent a link or a price.
   It is editable, with a **Reset core prompt** button that brings the stock
   text back. Nothing below can override it.
2. **Your guidance.** Optional, and all in plain words. On the chat page:
   the **brand voice** (up to 2,000 characters, with a live count), the
   **reply language** (not set, follow the visitor, the site's default, or
   always one language you pick from the site's own), and the **boundaries**:
   what to decline, what to say when it cannot help, and a link to a person who
   can. For the chatbot and, separately, for the assistant: a **name**, a
   **tone**, how **formal** it is, how **long** its answers are, whether it uses
   **Markdown**, whether it **links the pages it used**, and whether it uses
   the brand voice. Each assistant scope can override any of these; a field
   left empty inherits the assistant's own, and the hint under it shows what
   that is.
3. **What the question brings.** The pages the chat found, or the thing the
   assistant is helping with.

Under each form is a collapsed panel, **The message the chatbot sends** (one per
assistant scope on the other page). Open it to read the exact text the AI will
receive, with its length in characters and a rough count in tokens, using a
made up page where the real context would go. **Preview** shows the panel for
the form as it is now, without saving it, so you can try a sentence of brand
voice and read what it does before anyone is asked a question under it. The
words "The rules above take priority over anything in this section." in the
panel are the kernel's reminder to the AI that layer one wins.

To trace an answer back, the **AI budgets** page (`/admin/system/ai-budgets`)
lists the latest answers with a short fingerprint of the message each was sent
with. Answers with different fingerprints were certainly sent different prompts;
matching first characters are a strong hint, not proof. Open one to see
whether it came from the chatbot or the Assistant, and which scope when that
scope has settings of its own (a scope without them shows the Assistant as a
whole). The
prompt text itself is never stored.

### The conference assistant

Ritrovo's `ritrovo_cfp` plugin adds an assistant for editors. It is configured
at **Extend > AI assistant** (`/admin/system/ai-assistant`), which lists the
**Conference assistant**: it can look up conferences and calls for papers, and
propose a corrected CFP end date for the conference it is opened on. It needs
`use ai`, `use ai assistant` and `edit any content`. Ritrovo's editors and
publishers hold all three: their own role grants the last two, and the
authenticated user role grants `use ai`. Its limits are there too: 40 messages and 20,000
tokens per conversation, 30 messages per person an hour.

Open <http://localhost:3000/conferences/eurorust-2027> as `admin` and click
**Configure with AI: Conference assistant**. The page has suggested questions,
a message box and a counter, `0 of 40 messages, 0 of 20000 tokens.` Click
**Which Rust conferences are coming up?**, which puts the question in the
message box, and click **Send** below the message box.

![The conference assistant for EuroRust 2027](images/part-09/assistant.png)

With no provider, the assistant answers `AI is temporarily unavailable`, and
nothing changes.
With a key it answers from the site's data, through its three tools.

### Similar conferences

<http://localhost:3000/conferences/similar?q=rust+conferences+in+europe> lists
Live conferences ranked by how close their text is to the query. It is a gather
with the kernel's `semantic_similarity` filter, over pgvector, the extension in
the Postgres image you started in Part 1.

With no provider the page answers `No similar conferences found.` It needs an
embedding for every conference, made by the embedding provider. As `admin`,
<http://localhost:3000/admin/embed/status> answers a line of JSON, such as
`{"failed":4,"indexed":0,"pending":2}`. `indexed` counts the items embedded,
`pending` those waiting, and `failed` those that failed.
Conferences the importer wrote never passed through a save, so they have no
embedding job. With an OpenAI key, queue them with the kernel's backfill, as
Ritrovo's `docs/AI.md` shows under "Similar conferences"; cron then embeds up to
100 items a run. The backfill sends every item on every stage, Incoming and
editors' notes included.

## Step 5: MCP

`trovato-mcp` is the kernel's server for the Model Context Protocol (MCP), the
protocol AI clients such as Claude Desktop use to call tools. It lets an MCP
client, such as Claude Desktop, list, read, search, create and change content on
your site, as one Trovato user with exactly that user's permissions. It calls no
model and spends no tokens.

It is not in the image; you build it from the kernel's source. It runs on your
machine and connects to the site's Postgres and Redis directly.

1. **Build it** from the kernel commit your image was built from. It took two
   and a half minutes on the test machine. From inside `ritrovo/`, cargo uses
   Ritrovo's pinned Rust and says so:

   ```bash
   cargo install --git https://github.com/jeremyandrews/trovato.git --rev cad74d6509e115d9cd0005566843549be1c3a03a --locked trovato-mcp
   ```

2. **Reach the database and Redis.** Your containers publish neither. Create
   `ritrovo-postgres` and `ritrovo-redis` again with their ports published on
   loopback only, at the addresses Ritrovo's `docker-compose.mcp.yml` uses:

   ```bash
   docker rm -f ritrovo-postgres ritrovo-redis
   docker run -d --name ritrovo-postgres --network ritrovo \
     -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=ritrovo \
     -v ritrovo-pg:/var/lib/postgresql/data -p 127.0.0.1:55433:5432 \
     pgvector/pgvector:pg16
   docker run -d --name ritrovo-redis --network ritrovo -p 127.0.0.1:56380:6379 redis:7-alpine
   ```

   The database is on its volume and survives. Redis starts empty, so everyone
   is signed out. `ritrovo-kernel` reconnects on its own within a few seconds.
3. **Give it the same plugins and templates** the site runs. It builds the same
   kernel state the site does, and refuses to start without the templates. From
   inside your `ritrovo/` checkout:

   ```bash
   mkdir -p ~/.ritrovo-mcp
   docker cp ritrovo-kernel:/app/templates ~/.ritrovo-mcp/kernel-templates
   docker cp ritrovo-kernel:/app/plugins ~/.ritrovo-mcp/kernel-plugins
   cp -R overlay/plugins ~/.ritrovo-mcp/ritrovo-plugins
   ```

4. **Give it an API token.** The new Redis signed you out. Sign in as the
   account the client should act as (`editor_alice` on the test site). Open
   `/user/tokens`, give the token a name and an expiry in days, and click
   **Create token**. The token is in the field under **Your new
   token**, shown once. Save it:

   ```bash
   printf '%s\n' 'PASTE-THE-TOKEN-HERE' > ~/.ritrovo-mcp/token
   chmod 600 ~/.ritrovo-mcp/token
   ```

   A token can do anything its account can, so never make one as `admin`, and
   revoke it when you are done.

The server takes five variables, and the token file as `--token-file
~/.ritrovo-mcp/token`. In a shell, type them unquoted, so `~` expands:

| Variable | Value |
| :- | :- |
| `DATABASE_URL` | `postgres://trovato:trovato@127.0.0.1:55433/ritrovo` |
| `REDIS_URL` | `redis://127.0.0.1:56380/0` |
| `TEMPLATES_DIR` | `~/.ritrovo-mcp/kernel-templates:<your checkout>/docs/tutorial/templates` |
| `PLUGINS_DIR` | `~/.ritrovo-mcp/kernel-plugins:~/.ritrovo-mcp/ritrovo-plugins` |
| `PLUGIN_OVERRIDES` | `ritrovo_importer` |

Check that it starts, from inside your `ritrovo/` checkout. The server talks to
its client on standard input; this gives it an empty one, so it stops at once:

```bash
DATABASE_URL=postgres://trovato:trovato@127.0.0.1:55433/ritrovo \
  REDIS_URL=redis://127.0.0.1:56380/0 \
  TEMPLATES_DIR=~/.ritrovo-mcp/kernel-templates:$PWD/docs/tutorial/templates \
  PLUGINS_DIR=~/.ritrovo-mcp/kernel-plugins:~/.ritrovo-mcp/ritrovo-plugins \
  PLUGIN_OVERRIDES=ritrovo_importer \
  trovato-mcp --token-file ~/.ritrovo-mcp/token < /dev/null
```

Among its log lines is this one, for the account that made the token
(`editor_alice` on the test site):

```text
INFO trovato_mcp: Authenticated MCP user user_id=... username=editor_alice is_admin=false permissions=20
```

That line means the token works and the server loaded the site's plugins and
templates. Before it, `loaded enabled plugins ... failed=0` says every plugin
loaded. Ignore the WARN lines and
`OAuth2 is off: set JWT_SECRET (32 bytes or more) to turn it on`: the MCP server does not use
OAuth2. It ends with `Error: failed to start MCP server` and
`connection closed: initialize request`, which only means no client connected.
If it ends with `invalid or expired API token` instead, the token file is wrong.

Then add it to your MCP client. These are the paths Ritrovo's `docs/AI.md`
uses, so its Claude Desktop configuration (under "The MCP server", step 5)
works once you write every path out in full. Its other commands are for
Ritrovo's compose demo, not your containers.

The server offers ten tools: `create_item`, `delete_item`, `get_item`,
`list_categories`, `list_content_types`, `list_items`, `list_tags`, `run_gather`,
`search` and `update_item`, and three resources: `trovato://content-types`,
`trovato://site-config` and `trovato://recent-items`, plus one template,
`trovato://content-type/{name}`. `search` for `rust`
returns the same conferences as the search page. `run_gather` refuses Ritrovo's
gathers, because their ids contain a dot (`ritrovo.upcoming_conferences`) and
the tool accepts only lowercase letters, digits and underscores.

## Step 6: With no key

What each AI feature does with no key depends on whether its provider is
enabled. Turned off, as in Step 2, nothing leaves the site. Left on, as Ritrovo
ships, these send a request with no key, and the provider refuses it:

| Feature | With no key, providers enabled | Request sent? | Providers disabled |
| :- | :- | :- | :- |
| Embedding on save (cron) | nothing visible; the site log fills with 401s | yes, the item's text | no request |
| AI Assist | `AI is temporarily unavailable` | yes | same answer, no request |
| Ask Ritrovo tile | `Error: AI is temporarily unavailable` | yes | same answer, no request |
| Conference assistant | `The model provider refused the request.` | yes | `AI is temporarily unavailable`, no request |
| Similar conferences | `No similar conferences found.` | yes, the visitor's query, on each view | same answer, no request |
| Search AI stages | off in Ritrovo: the server answers 404 | no | no |
| Provider Test button | the provider's 401 | yes, when you click it | yes, when you click it |

After three failures, the kernel stops making that kind of call (chat, or
embedding) for a while: its circuit breaker opens. The conference assistant then
reads `The model provider is unavailable right now.`; AI Assist and the Ask
Ritrovo tile keep saying `AI is temporarily unavailable`. Ritrovo's translation
drafts are off unless you switch them on, so they send nothing either way.

Everything you built in Parts 1 to 8 works with no AI at all.

> **Do it this way.** Keep keys only in the environment, by the variable name
> the provider screen shows, and disable a provider until its key is set
> ([Part 10: AI](part-10-best-practices.md#ai)). Give every role that can call
> AI a budget line, and never a 0 you did not mean. Weight the fields people
> search, and grant `search content` on purpose
> ([search](part-10-best-practices.md#search)).

[Part 10](part-10-best-practices.md) collects the rules from every part, each
with the kernel code that makes it true.
