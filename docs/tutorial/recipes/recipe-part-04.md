# Recipe: Part 4: The editorial engine

> **Synced with:** `docs/tutorial/part-04-editorial-engine.md`
> **Sync hash:** 6d81f3a2
> **Last verified:** 2026-11-29
>
> Before you start, run `docs/tutorial/recipes/sync-check.sh` to check that this recipe matches the current tutorial.

---

## Prerequisites

- Part 2 finished (Part 3 is not needed): kernel `ghcr.io/jeremyandrews/trovato:nightly-cad74d6`, Ritrovo at `f48b9a10ea42b81746d2665500c578d8345ec7a1`, the import done.
- Sign-in is limited to five attempts a minute from one address; a sixth answers "Too many requests" for 60 seconds. Use a separate browser profile for each of `admin`, `editor_alice` and `publisher_bob` (and `viewer_carol`), and one private window signed in as nobody for the visitor.

---

## Step 1: People and roles

### 1.1 Create three accounts

`[UI]` Sign in as `admin` / `ritrovo-tutorial-pw`. Open **People > Users** (`/admin/people`), then **Add user** (`/admin/people/add`):

| Field | Value |
| :- | :- |
| Username | `editor_alice` |
| Email | `editor_alice@ritrovo.example` |
| Password | `ritrovo-editor-demo` |
| Active | ticked |
| Roles | `editor` |

Click **Create user**.

**Verify:** The users list opens with the new row, status Active. There is no confirmation message.

`[UI]` Create `publisher_bob` (password `ritrovo-publisher-demo`) and `viewer_carol` (password `ritrovo-viewer-demo`) the same way, with no role ticked.

### 1.2 Give Bob a role on the edit form

`[UI]` Click **Edit publisher_bob** in the list, tick **publisher**, and click **Save changes**.

### 1.3 Give Carol a role from the command line

`[CLI]`

```bash
docker exec ritrovo-kernel ./trovato user role-add viewer_carol viewer
```

**Verify:**

```text
User 'viewer_carol' now has role 'viewer'.
Running servers have dropped their cached copies; the next request reads the database.
```

`./trovato user roles viewer_carol` lists her roles.

### 1.4 Roles and permissions

`[UI]` Open **People > Roles** (`/admin/people/roles`), then **People > Permissions** (`/admin/people/permissions`), then the **Who can do this?** link at the foot of the permission grid (shown to someone who may change permissions, such as `admin`).

**Verify:** The roles page shows permission counts `editor` 13, `publisher` 17, `viewer` 2. The grid has one row per permission, one column per role, and a **Declared by** column naming "Kernel" or a plugin. **Who can do this?** says the page needs "administer users" and that no role holds it.

---

## Step 2: Stages

`[UI]` Open **Configuration > Stages** (`/admin/structure/stages`).

**Verify:**

| Label | Visibility | Weight | In use by |
| :- | :- | :- | :- |
| Incoming | internal | 0 | about 5,650 items |
| Curated | internal | 5 | 6 items |
| Legal Review | internal | 7 | nothing |
| Live | public | 10 | the rest, plus aliases, menu links and tiles |

`[UI]` As `admin`, on `/admin/content`, type `Garden City RubyConf` in **Title contains**, click **Filter**, click its title, then the form's **View** tab. Copy the `/item/` address. Open it in the private window, then as `viewer_carol`, then as `editor_alice` and `publisher_bob`.

**Verify:** The private window and Carol get "Page not found". Alice and Bob see the page.

---

## Step 3: The workflow

### 3.1 Alice promotes

`[UI]` Sign in as `editor_alice` / `ritrovo-editor-demo`. Open **Content > Content** (`/admin/content`), filter on `Garden City RubyConf`, and tick its row. In **Bulk action** choose **Move selected to stage**, target stage **Curated**, and click **Apply**.

**Verify:** Alice's bulk list offers only **Move selected to stage**. The message is:

```text
Done: 1 item moved.
```

`[UI]` The list forgets its filter after a bulk action. Filter on `Garden City RubyConf` again, tick it, and move it to **Live**.

**Verify:**

```text
Error: 0 items moved. Failed: 1.
```

### 3.2 Bob publishes

`[UI]` An open edit form locks its item for three minutes (Step 5), so close a form you do not save before another account opens the same item. Sign in as `publisher_bob` / `ritrovo-publisher-demo`, find the conference, and click **Edit Garden City RubyConf**. In **Move to stage**, choose **Live** and click **Save**.

**Verify:** **Move to stage** offers **Stay on Curated**, **Incoming** and **Live**. The message is:

```text
Done: Conference Garden City RubyConf has been updated.
```

Reloading the private window opens the conference page for the visitor. It is not on `/conferences` (it was in 2015).

### 3.3 Ritrovo's editorial screen

`[UI]` As Bob, open `/admin/content/editorial` and click the **Curated** tab. Do not use it for moves.

**Verify:** A plain page with tabs per stage, a checkbox per conference and one button per move Bob may make.

---

## Step 4: Fix a typo safely

### 4.1 Every save is live

`[UI]` As Alice, find `RustConf 2027` on `/admin/content` and click **Edit RustConf 2027**. Change **City** from `Portland` to `Portland, Oregno`. In **Revision log message** type `City: add the state`. Click **Save**. Load `/conferences/rustconf-2027` in the private window.

**Verify:** The typo is public.

### 4.2 Compare and revert

`[UI]` Open the conference's **Revisions** tab (`/item/{id}/revisions`). Pick Alice's revision and the one under it in the two radio columns and click **Compare selected**. Go back and click **Revert to the revision of …** on the row under Alice's.

**Verify:** The history lists Alice's save on top with "City: add the state" and the Part 1 save "Created via admin UI" at the bottom (Part 3's two saves between, if you did Part 3). The comparison shows the City row with the old value removed and the new one added. The revert acts at once with no message; a new top row reads `Reverted to revision` and an id, and the private window shows `Portland`.

### 4.3 Turn on content moderation

`[UI]` As `admin`, open **Structure > Content types**, edit **Conference**, tick **Moderate content of this type** in **Publishing options**, and click **Save content type**.

`[UI]` Open **People > Permissions**, tick these boxes, and click **Save permissions**:

| Permission | editor | publisher |
| :- | :- | :- |
| `use editorial transition create_new_draft` | ✓ | ✓ |
| `use editorial transition publish` | | ✓ |
| `view latest version` | ✓ | ✓ |

### 4.4 Alice saves a draft

`[UI]` As Alice, edit `RustConf 2027`. Set **City** to `Portland, Oregon`, type `City: add the state` as the log message, and click **Save**. Then open `/item/{id}/latest`.

**Verify:** The form's **Moderation state** box says "Current state: Published" and **Change to** offers only **Draft**. The private window still shows `Portland`. The latest page says:

> This draft is ahead of the published version of RustConf 2027, which visitors see.

### 4.5 Bob publishes it

`[UI]` As Bob, open **Content > Moderated content** (`/admin/content/moderated`). Click **Revisions of RustConf 2027** and **Compare selected**. Back on **Moderated content**, click **Edit RustConf 2027**. Set **Moderation state** to **Published**, leave **Move to stage** on **Stay on Live**, type a log message, and click **Save**.

**Verify:** Moderated content lists RustConf 2027 as Draft, ahead of the published version. The top revision row is marked **Draft**. The edit form opens on the draft. Its **Moderation state** box says "Current state: Draft" and offers **Draft** and **Published**. After the save, the private window shows `Portland, Oregon`, and the history shows Alice's draft and Bob's publish, each with author and log message.

---

## Step 5: Keep editors from colliding

`[UI]` As Alice, open a conference's edit form. While it is open, open the same form as Bob.

**Verify:** Bob sees (your time differs):

```text
Warning: editor_alice is editing this item. A save made now is refused until they finish, or until their lock lapses at 00:50 UTC if they stop editing.
```

If Bob saves, the form comes back with "Another editor is editing this item. Your changes were not saved; try again when they have finished, or break their lock." Close the form you are not going to save.

---

## Step 6: Who did what

`[UI]` As `admin`, open **Reports > Audit log** (`/admin/reports/audit`).

**Verify:** Each row has a time, user, action, type and id, the address and details. The log lists the three accounts and their roles from Step 1, Alice's and Bob's saves, the bulk moves, and Alice's draft with `moderation_state=draft` in its details. A stage move shows as action `update` on type `item`, with the title, type and status in its details but not the stage.
