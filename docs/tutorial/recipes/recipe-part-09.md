# Recipe: Part 9: Search and AI

> **Synced with:** `docs/tutorial/part-09-ai-and-search.md`
> **Sync hash:** 871650a8
> **Last verified:** 2026-11-29
>
> Before you start, run `docs/tutorial/recipes/sync-check.sh` to check that this recipe matches the current tutorial.

---

## Prerequisites

- Part 8 finished: `ritrovo-kernel` created with `--env-file ../ritrovo.env`, admin `admin` / `ritrovo-tutorial-pw`.
- Kernel `ghcr.io/jeremyandrews/trovato:nightly-cad74d6`; Ritrovo at `f48b9a10ea42b81746d2665500c578d8345ec7a1`.
- Optional: an Anthropic API key, an OpenAI API key, or both. Every step works without one; the expected outputs below are the no-key ones unless marked.
- Step 5 only: a Rust toolchain (`cargo install`), about 3 minutes of build time.
- Run commands from inside the `ritrovo/` checkout.

---

## Step 1: Search

### 1.1 The search page and the API

`[UI]` Open <http://localhost:3000/search?q=rust>, signed in or not.

**Verify:** On the test site: `5 results for "rust"`, Trieste Rust Day 2027, RustConf 2027, RustLab Firenze 2026, EuroRust 2027 and the About Ritrovo page (the API ranks RustLab above RustConf). Yours depends on what is Live today. The administrator gets the same results.

`[CLI]`

```bash
curl -s 'http://localhost:3000/api/v1/search?q=rust'
```

**Verify:** JSON of this shape:

```text
{"data":[{"id":"1b212fc5-...","type":"conference","title":"Trieste Rust Day 2027","rank":0.75990885,"snippet":"Trieste <mark>Rust</mark> Day 2027 ","url":"/item/1b21..."}...
```

### 1.2 Rebuild the browser index

`[CLI]`

```bash
docker exec ritrovo-kernel ./trovato search rebuild
```

**Verify:**

```text
A full search index rebuild will run at the next cron run (if the trovato_search plugin is installed).
```

Within 300 seconds, `docker logs ritrovo-kernel` shows `search index: full build reason=a full rebuild was requested`.

### 1.3 Field weights

`[UI]` Go to **Structure > Content types**, click **Manage fields of Conference**, then **Search config** (`/admin/structure/types/conference/search`).

**Verify:** The title is A, **Description** B, **City** and **Country** C. Other text fields, including **Editor Notes** and **Source ID**, are D. The screen has **Weight a field**, **Set weight**, **Remove the weight of** per row, and **Reindex all content**.

`[CLI]`

```bash
curl -s 'http://localhost:3000/api/v1/search?q=paragraph'
curl -s 'http://localhost:3000/api/v1/search?q=Parigi'
```

**Verify:** The first finds one result, Trieste Rust Day 2027: its description, sent through Part 5's form as a plain string, is searched at B. The second has `"total":0`.

### 1.4 Search report and settings

`[UI]` Open **Reports > Search report** (`/admin/reports/search`), then **Configuration > Search settings** (`/admin/config/search`). Leave the **AI stages** off.

**Verify:** The report shows searches for the last 7, 30 or 90 days, top queries (with "rust" at the top) and searches that found nothing. In search settings, every AI stage is off.

---

## Step 2: AI providers

### 2.1 The provider screen

`[UI]` Go to **Extend > AI providers** (`/admin/system/ai-providers`).

**Verify:** Anthropic (chat, `claude-haiku-5-5`) and OpenAI (embeddings, `text-embedding-3-small`), both Enabled. The **API Key** column shows `RITROVO_ANTHROPIC_API_KEY (not set)` and `RITROVO_OPENAI_API_KEY (not set)`.

### 2.2 What the site sends with no key

`[UI]` Go to **Reports > Recent log messages**, type `AI provider` in **Message contains**, and click **Filter**.

**Verify:** Rows like:

```text
services::ai_provider | AI provider call failed | http_status=401 model=text-embedding-3-small operation=embedding provider=0193a5a0-0005-7000-8000-000000000002
```

### 2.3 Turn both providers off

`[UI]` On the AI providers screen:

1. Click **Edit Anthropic**, uncheck **Enabled**, and click **Save provider**.
2. Click **Edit OpenAI**, uncheck **Enabled**, and click **Save provider**.

Do not click **Save defaults**.

**Verify:** The list says `Done: Provider "Anthropic" has been updated.` (and the same for OpenAI). Both show **Disabled**.

### 2.4 The Test button

`[UI]` Click **Test Anthropic**.

**Verify:** With no key, the **Connection Test Result** panel shows:

```text
❌ HTTP 401 Unauthorized: {"type":"error","error":{"type":"authentication_error","message":"x-api-key header is required"},...
```

### 2.5 Adding a key (only with a key)

`[CLI]` Add a line only for a key you have. Never add the variable with an empty value.

```bash
echo 'RITROVO_ANTHROPIC_API_KEY=sk-ant-...' >> ../ritrovo.env
echo 'RITROVO_OPENAI_API_KEY=sk-...' >> ../ritrovo.env
```

`[CLI]` Recreate the kernel with the `docker rm -f ritrovo-kernel` and `docker run` from Part 8, Step 1, unchanged.

`[UI]` Edit the provider, check **Enabled**, save, and click **Test Anthropic** (or **Test OpenAI**).

**Verify:** The provider screen says `(set)` for each key you added. A working key answers `✅ Connected successfully (HTTP 200 OK)`.

---

## Step 3: Budgets

`[UI]` Go to **Extend > AI budgets** (`/admin/system/ai-budgets`). Leave the values as Ritrovo set them.

**Verify:** Usage for the period at the top, per provider, with the top users. Under **Budget Configuration**: **Budget Period** Daily, **Action When Limit Exceeded** Deny request, and for each provider `authenticated` 20000, `editor` 100000, `publisher` 100000. Ritrovo's file also caps its translation drafts at 20,000 tokens a day (`plugin_defaults`). The grid has a column **authenticated** beside **authenticated user**.

---

## Step 4: AI in the site

### 4.1 AI Assist

`[UI]` As `admin`, open any conference's edit form. Click **AI Assist** next to **Summary** and choose **Shorten**.

**Verify:** The popover offers **Rewrite**, **Expand**, **Shorten**, **Translate** and **Adjust Tone**. With no provider it reads `AI is temporarily unavailable`, with a **Dismiss** button. With a key it shows the shortened text.

### 4.2 The Ask Ritrovo chat tile

`[UI]` Signed in, open any public page. In the **Ask Ritrovo** sidebar tile, type `Rust` and click **Send**. Then open **Extend > AI chat** (`/admin/system/ai-chat`).

**Verify:** With no provider: `Error: AI is temporarily unavailable`. **Requests per hour per user** is 20.

### 4.3 The conference assistant

`[UI]` Open **Extend > AI assistant** (`/admin/system/ai-assistant`). Then, as `admin`, open <http://localhost:3000/conferences/eurorust-2027>, click **Configure with AI: Conference assistant**, click **Which Rust conferences are coming up?**, and click **Send** below the message box.

**Verify:** The settings list the **Conference assistant** with 40 messages and 20,000 tokens per conversation and 30 messages per person an hour. The assistant page shows `0 of 40 messages, 0 of 20000 tokens.` before you send. With no provider it answers `AI is temporarily unavailable`, and nothing changes.

### 4.4 Similar conferences

`[UI]` Open <http://localhost:3000/conferences/similar?q=rust+conferences+in+europe>, then, as `admin`, <http://localhost:3000/admin/embed/status>.

**Verify:** With no provider: `No similar conferences found.` The status page answers a line of JSON, such as `{"failed":4,"indexed":0,"pending":2}`. `indexed` counts the items embedded, `pending` those waiting, and `failed` those that failed.

---

## Step 5: MCP

### 5.1 Build it

`[CLI]`

```bash
cargo install --git https://github.com/jeremyandrews/trovato.git --rev cad74d6509e115d9cd0005566843549be1c3a03a --locked trovato-mcp
```

**Verify:** `trovato-mcp` is installed (two and a half minutes on the test machine).

### 5.2 Publish Postgres and Redis on loopback

`[CLI]`

```bash
docker rm -f ritrovo-postgres ritrovo-redis
docker run -d --name ritrovo-postgres --network ritrovo \
  -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=ritrovo \
  -v ritrovo-pg:/var/lib/postgresql/data -p 127.0.0.1:55433:5432 \
  pgvector/pgvector:pg16
docker run -d --name ritrovo-redis --network ritrovo -p 127.0.0.1:56380:6379 redis:7-alpine
```

**Verify:** `ritrovo-kernel` reconnects within a few seconds. Everyone is signed out.

### 5.3 Copy plugins and templates

`[CLI]` From inside `ritrovo/`:

```bash
mkdir -p ~/.ritrovo-mcp
docker cp ritrovo-kernel:/app/templates ~/.ritrovo-mcp/kernel-templates
docker cp ritrovo-kernel:/app/plugins ~/.ritrovo-mcp/kernel-plugins
cp -R overlay/plugins ~/.ritrovo-mcp/ritrovo-plugins
```

### 5.4 An API token

`[UI]` Sign in again (5.2 signed you out) as the account the client should act as (`editor_alice` on the test site; never `admin`), open `/user/tokens`, give the token a name and an expiry in days, and click **Create token**. The token is in the field under **Your new token**, shown once.

`[CLI]`

```bash
printf '%s\n' 'PASTE-THE-TOKEN-HERE' > ~/.ritrovo-mcp/token
chmod 600 ~/.ritrovo-mcp/token
```

### 5.5 Check that it starts

`[CLI]`

```bash
DATABASE_URL=postgres://trovato:trovato@127.0.0.1:55433/ritrovo \
  REDIS_URL=redis://127.0.0.1:56380/0 \
  TEMPLATES_DIR=~/.ritrovo-mcp/kernel-templates:$PWD/docs/tutorial/templates \
  PLUGINS_DIR=~/.ritrovo-mcp/kernel-plugins:~/.ritrovo-mcp/ritrovo-plugins \
  PLUGIN_OVERRIDES=ritrovo_importer \
  trovato-mcp --token-file ~/.ritrovo-mcp/token < /dev/null
```

**Verify:** A line for the token's account (`editor_alice` on the test site):

```text
INFO trovato_mcp: Authenticated MCP user user_id=... username=editor_alice is_admin=false permissions=20
```

Before it, `loaded enabled plugins ... failed=0`. Ignore the WARN lines and the INFO line `OAuth2 is off`. It ends with `Error: failed to start MCP server` and `connection closed: initialize request`, which means no client connected. `invalid or expired API token` means the token file is wrong.

### 5.6 Add it to your MCP client

`[UI]` Use the Claude Desktop configuration in Ritrovo's `docs/AI.md` ("The MCP server", step 5), with every path written out in full.

**Verify:** The client lists ten tools (`create_item`, `delete_item`, `get_item`, `list_categories`, `list_content_types`, `list_items`, `list_tags`, `run_gather`, `search`, `update_item`) and three resources (`trovato://content-types`, `trovato://site-config`, `trovato://recent-items`), plus the template `trovato://content-type/{name}`. `search` for `rust` returns the same conferences as the search page.

---

## Step 6: With no key

`[UI]` No new action. Compare what you saw in Steps 2 and 4 with the part's table.

**Verify:** With the providers disabled, nothing leaves the site: AI Assist and the Ask Ritrovo tile give the same answers as above, the conference assistant answers `AI is temporarily unavailable`, Similar conferences says `No similar conferences found.`, search AI stages answer 404, and only the provider Test button sends a request when you click it.
