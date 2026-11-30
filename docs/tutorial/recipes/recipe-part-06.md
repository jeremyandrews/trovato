# Recipe: Part 6: Community

> **Synced with:** `docs/tutorial/part-06-community.md`
> **Sync hash:** d4894e4d
> **Last verified:** 2026-11-29
>
> Before you start, run `docs/tutorial/recipes/sync-check.sh` to check that this recipe matches the current tutorial.

---

## Prerequisites

- Part 5 finished. `admin` / `ritrovo-tutorial-pw` and `viewer_carol` / `ritrovo-viewer-demo` exist.
- Kernel `ghcr.io/jeremyandrews/trovato:nightly-cad74d6`; Ritrovo at `f48b9a10ea42b81746d2665500c578d8345ec7a1`.
- A browser that can create a passkey.
- Keep `admin` signed in in the normal window. Use a private window for the attendee and the others.
- Registration allows 3 attempts an hour from one address; a failed validation counts as one.

---

## Step 1: Choose who may register

`[UI]` As `admin`, open **Configuration > Site settings** (`/admin/config/site`). In **User registration**, select **Visitors, but administrator approval is required** and click **Save settings**. Leave **Notify admin when new users register** off.

**Verify:** **Open** was selected before the change. The message is:

```text
Done: Settings saved successfully.
```

---

## Step 2: Register as an attendee

`[UI]` In the private window, open <http://localhost:3000/user/register>. Under **Create new account**:

| Field | Value |
| :- | :- |
| Username | `attendee_dan` |
| Email address | `dan@attendee.example` |
| Password | `dan-attendee-pw-2026` |
| Confirm password | `dan-attendee-pw-2026` |

Click **Create new account**.

**Verify:**

> Thank you for applying for an account. Your account is currently pending approval by the site administrator.

`[UI]` Try to sign in as `attendee_dan` at `/user/login`.

**Verify:** "Invalid username or password".

---

## Step 3: Approve the account

`[UI]` In the admin window, open **People > Users** (`/admin/people`). Click **Edit attendee_dan**. Under **Status and permissions**, tick **Active** and click **Save changes**. Leave the roles alone.

**Verify:** Before the change `attendee_dan` shows **Blocked**; after it, you are back on the list and Dan is Active.

`[UI]` In the private window, sign in as `attendee_dan` / `dan-attendee-pw-2026`.

**Verify:** Sign-in works.

---

## Step 4: The attendee's pages

`[UI]` As Dan, click **Account** (`/user/profile`), then **Your profile** (`/user/bio`). In **About you**, type:

```text
Rust developer in Lyon. First EuroRust this year.
```

Click **Save profile**.

**Verify:** **Account** shows username, email address and timezone, a password change, **Download my data (JSON)**, API tokens and **Delete my account**. After saving the bio, the page says "Your profile has been saved." and shows the text under **How it will read**.

---

## Step 5: Sign in with a passkey

### 5.1 Register a passkey

`[UI]` As Dan, type the address <http://localhost:3000/user/passkeys>. Under **Name this device (optional)**, type `laptop` and click **Register a passkey**. Confirm in the browser or password manager.

**Verify:** The passkey appears under **Your passkeys**. If you open the site at any address other than `http://localhost:3000`, the passkey is refused unless `SITE_URL` matches the browser's address.

### 5.2 Sign in with it

`[UI]` Click **Logout**, open `/user/login`, type `attendee_dan` in **Username or e-mail address**, and click **Sign in with a passkey**. Confirm on your device. Leave Dan's password in place.

**Verify:** You are signed in as Dan with no password typed.

### 5.3 Sessions

`[UI]` Open `/user/sessions`.

**Verify:** **Active sessions** lists each signed-in device with its IP address, sign-in time and last activity, and marks this browser "(this device)". **Rename** and **Sign out everywhere else** are offered.

---

## Step 6: Set how comments work

`[UI]` As `admin`, open **Structure > Content types**, edit **Conference** (`/admin/structure/types/conference/edit`), and read **Comment settings**. Leave them.

**Verify:** Comments Open, Display mode Threaded, Display order Oldest first, Comments per page 50.

`[UI]` Open <http://localhost:3000/> signed out.

**Verify:** Under the welcome text: "Comments", "No comments yet. Be the first to comment!"

`[UI]` Edit the page type (`/admin/structure/types/page/edit`), set **Comments** to **Hidden: not shown, no new comments**, and click **Save content type**.

**Verify:** The front page loses its empty thread.

---

## Step 7: Post, reply and edit

### 7.1 Dan posts

`[UI]` As Dan, open <http://localhost:3000/conferences/eurorust-2027>. Under **Add a Comment**, in **Your comment**, type:

```text
Is anyone else coming from Lyon? Happy to share a train.
```

Leave **Subject (optional)** empty. Click **Post Comment**.

**Verify:** The page reloads at the comment, says "Your comment was posted." and the heading reads **Comments (1)**.

### 7.2 Carol replies

`[UI]` Click **Logout**, sign in as `viewer_carol` / `ritrovo-viewer-demo`, open the same page, and click **Reply** under Dan's comment. Type:

```text
Yes! Train from Lyon Part-Dieu on the first morning. See you there.
```

Click **Post Comment**.

**Verify:** The form said "Replying to comment …" with a **Cancel** button. The reply sits under Dan's comment, indented, and the heading reads **Comments (2)**.

### 7.3 Dan edits

`[UI]` Sign back in as Dan. Click **Edit** on his comment. In **Edit comment** (`/comment/{id}/edit`), change the text to:

```text
Is anyone else coming from Lyon? Happy to share a train, either day.
```

Click **Save**.

**Verify:** Dan's comment has **Reply** and **Edit** and no **Delete**. Back on the conference: "Your comment has been updated." Within 30 seconds both comments appear in the **Recent Comments** tile.

---

## Step 8: Moderate

`[UI]` As `admin`, open **Content > Comments** (`/admin/content/comments`). Click **Unpublish** on Carol's reply and reload the conference in Dan's window. Then click **Approve** on her row. Leave **Comment settings** below the list as it is (**New comments**: Publish immediately).

**Verify:** The list shows each comment's author, item, status and time, with **Unpublish**, **Mark as spam**, **Edit** and **Delete** per row. After Unpublish the reply is gone from the thread (the **Recent Comments** tile drops it at the next cron run, within 30 seconds); after Approve it is back.

---

## Step 9: Follow a conference

`[UI]` Open **Content > Content** (`/admin/content`), type `EuroRust 2027` into **Title contains**, and click through to its edit form: the address bar reads `/admin/content/<id>/edit`. That `<id>` is the one you need.

`[UI]` As Dan, open **Your profile** (`/user/bio`) and click **Your subscriptions**.

**Verify:** The address is `/user/{Dan's id}/subscriptions` and the page says "You are not following any conferences yet."

`[UI]` Open that address with `?conference=` and the EuroRust id added:

```text
http://localhost:3000/user/<Dan's id>/subscriptions?conference=<EuroRust's id>
```

Click **Subscribe** next to **EuroRust 2027**.

**Verify:**

> You are now subscribed to EuroRust 2027.

EuroRust 2027 is listed with **Unsubscribe** beside it.

---

## Step 10: Mail

`[UI]` As `admin`, open **Configuration > Site settings**, scroll to **Email delivery**, and click **Send test email**.

**Verify:** **SMTP host** reads "not configured: mail is not sent". The test answers:

```text
Error: Email service is not configured. Set the SMTP_HOST environment variable and restart the server.
```

The kernel sends nothing and queues nothing for later: the outbox table that
the mail workers drain stays empty, and no admin screen shows it.
