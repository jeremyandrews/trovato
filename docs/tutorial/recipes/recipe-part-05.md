# Recipe: Part 5: Forms and user input

> **Synced with:** `docs/tutorial/part-05-forms-and-input.md`
> **Sync hash:** 13537925
> **Last verified:** 2026-11-29
>
> Before you start, run `docs/tutorial/recipes/sync-check.sh` to check that this recipe matches the current tutorial.

---

## Prerequisites

- Part 4 finished: accounts `editor_alice` / `ritrovo-editor-demo`, `publisher_bob` / `ritrovo-publisher-demo`, `viewer_carol` / `ritrovo-viewer-demo`, and content moderation on for conferences with the Part 4 permissions.
- Kernel `ghcr.io/jeremyandrews/trovato:nightly-cad74d6`; Ritrovo at `f48b9a10ea42b81746d2665500c578d8345ec7a1`.
- A browser profile per account and a private window for the visitor, as in Part 4.

---

## Step 1: The submission form

### 1.1 Step 1 of the form

`[UI]` Sign in as `viewer_carol`. On the second header row, click **Submit a Conference** (`/conferences/submit`). Click **Continue** with every field empty.

**Verify:** The browser stops the form at **Conference name** and sends nothing. A request sent past the browser's check comes back with:

```text
Give the conference a name.
Give the conference a start date.
Give the conference a end date.
Give a country, or mark the conference as online.
```

`[UI]` Fill in and click **Continue**:

| Field | Value |
| :- | :- |
| Conference name | `Trieste Rust Day 2027` |
| Website | `https://example.com/trieste-rust` |
| Start date | `2027-05-08` |
| End date | `2027-05-10` |
| City | `Trieste` |
| Country | `Italy` |

### 1.2 Step 2 of the form

`[UI]` In **Call for papers address** enter `https://example.com/trieste-rust/cfp`. In **Call for papers closes** enter `2027-06-01`. In **Description** enter `First paragraph.`, a blank line, then `Second paragraph.`. Click **Review**.

**Verify:**

```text
The call for papers closes after the conference ends. A CFP cannot close after the event it is for.
```

`[UI]` Change **Call for papers closes** to `2027-03-01` and click **Review**.

**Verify:** Step 3 shows what you entered, with the description escaped as plain text, and a note that the form cannot take a logo or topics.

### 1.3 Submit

`[UI]` Click **Submit this conference**.

**Verify:**

> Thank you. Trieste Rust Day 2027 has been sent to the editors. It is not on the site yet. Every submission arrives on the Incoming stage and is read by an editor before it is published, so it will not appear in the conference listing, or in search, until one of them has reviewed it. Nobody will chase you for more detail: if something is missing, an editor fills it in.

---

## Step 2: Where it lands

### 2.1 Where it lands

`[UI]` None: the plugin writes the row itself rather than through the kernel's save path, so it carries no revision and no audit entry, and its description is stored as a plain string rather than through the block editor's structured format (2.2 shows what that means for how it renders).

**Verify:** Carol gets "Page not found" at the submission's `/item/{id}`, because Incoming is internal.

### 2.2 Alice promotes it

`[UI]` Sign in as `editor_alice` and open **Content > Content** (`/admin/content`). Click the submission's title, then the form's **View** tab; do not save the edit form. Back on **Content > Content**, tick its row, choose **Move selected to stage**, target **Curated**, and click **Apply**.

**Verify:** The submission is the top row, author `viewer_carol`, status **Unpublished**. The View page shows the description as escaped text in one paragraph, and the CFP badge. The move says "Done: 1 item moved."

### 2.3 Bob makes it public

`[UI]` Sign in as `publisher_bob`, open **Content > Content**, filter on `Trieste Rust Day 2027`, and tick the row. Apply two bulk actions, each with **Apply**:

1. **Move selected to stage**, target **Live**. The list forgets its filter after each action, so filter and tick the row again.
2. **Publish selected**.

Open the submission's address in the private window, then `/cfps`.

**Verify:** "Done: 1 item moved." then "Done: 1 item published." The page is public, and the conference is on `/cfps`. Do not save a submitted conference from its edit form: the block editor opens the description empty and saving erases it.

---

## Step 3: Rich text

### 3.1 The block editor

`[UI]` Open any conference's edit form.

**Verify:** The Description field is an editor with "Start writing or click + to add a block...". Its scripts load from the site itself, under `/static/js/vendor/editorjs/`.

### 3.2 Enable trovato_block_editor

`[CLI]`

```bash
docker exec ritrovo-kernel ./trovato plugin enable trovato_block_editor
docker restart ritrovo-kernel
```

**Verify:**

```text
Plugin 'trovato_block_editor' enabled.
Note: if the server is running, restart it for CLI changes to take effect.
Running servers have dropped their cached copies; the next request reads the database.
```

### 3.3 Text formats

`[UI]` As `admin`, open **Configuration > Text formats** (`/admin/config/formats`).

**Verify:**

| Format | What it does | Roles |
| :- | :- | :- |
| Filtered HTML | Limit to allowed tags | authenticated user, editor, publisher |
| Full HTML | Trusted HTML (scripts and event handlers removed) | publisher |
| Plain Text | Escape all HTML | every role |

---

## Step 4: Calls for papers

### 4.1 The list

`[UI]` Open `/cfps` in the private window.

**Verify:** RustConf 2027 from Part 1 and the submission you published.

### 4.2 The countdown badge

`[UI]` Open the submission's page.

**Verify:** Under the title, a badge like this (the number of days differs):

```text
CFP Open — 92 days left
```

### 4.3 The date check that only logs

`[UI]` As `admin`, edit an imported conference that has a call for papers, such as Appdevcon (not your submission), set its **CFP End Date** after its **End Date**, and save. Open **Reports > Recent log messages** (`/admin/reports/log`). Then put the date back and save.

**Verify:** The save succeeds. The log has a warning of this form:

```text
saving "Appdevcon" anyway: The call for papers closes on 2027-12-31, after the conference ends on 2027-03-18. A CFP cannot close after the event it is for.
```

### 4.4 CAPTCHA

`[UI]` No action. `trovato_captcha` is on for a new site from kernel 0.107 and
does nothing until `SLOT_FORM_HUMAN_CHECK=plugin:trovato_captcha` chooses it; this
site does not. To turn it off:

```bash
docker exec ritrovo-kernel ./trovato plugin disable trovato_captcha
```

**Verify:** The submission form shows no CAPTCHA, whether the plugin is on or
off.

---

## Step 5: Kernel form features

`[UI]` As `admin`, open `/admin/content/add/conference`, then leave the form with **Cancel**.

**Verify:** **Conference Name**, **Start Date** and **End Date** are marked required. The browser stops an empty send; a request sent empty past the browser's check comes back with "Title is required.", "Start Date is required." and "End Date is required.", at the top and under each field. **Publishing options** has **Promoted to front page**, **Sticky at top of lists**, **Authored by** and **Authored on (UTC)**. The **Moderation state** box takes the place of **Published**, and there is no **Move to stage**. **Preview** is offered.
