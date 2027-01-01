# Part 6: Community

So far only you and your staff have accounts. Now a visitor signs up as an
attendee, waits for you to let them in, signs in with a passkey, comments
on a conference and follows it. You choose who may register, approve the new
account, set how comments work on each content type, moderate them, and see
what the site does about mail when it has no mail server.

| | |
| :- | :- |
| You need | Part 5 finished, and a browser that can create a passkey |
| Kernel | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` |
| Time | about 30 minutes |

You switch between accounts often in this part. Keep `admin` signed in in your
normal window, and use a private window for the attendee and the others.

## Step 1: Choose who may register

Sign in as `admin` and open **Configuration > Site settings**
(`/admin/config/site`). The **User registration** section has three choices:

- **Open**: anyone can register.
- **Visitors, but administrator approval is required**: a new account stays
  blocked until an administrator activates it.
- **Admin only**: administrators create accounts, and `/user/register` is
  closed.

**Open** is selected. Ritrovo set it, with this file from `demo/config/`:

```yaml
# User registration mode: open with admin approval
key: allow_user_registration
value: true
```

The comment says approval, but the value means **Open**. `allow_user_registration`
is the kernel's older yes-or-no setting, kept as a fallback, and `true` reads as
Open. The setting the kernel uses now is `user_registration`, with the values
`open`, `approval` and `admin_only`. A site that sets neither is Admin only.

Select **Visitors, but administrator approval is required** and click **Save
settings**:

```text
Done: Settings saved successfully.
```

![Site settings with registration set to administrator approval](images/part-06/registration-mode.png)

Any save of this form writes `user_registration` and removes the old
`allow_user_registration` row. On your site that happened when you saved the
front page in Part 3, so `user_registration` is now the only source of the
setting. It is a site variable, so `config export` writes it as
`variable.user_registration.yml`, and Part 8 puts it in your own config set.
The **Notifications** section on the same page has **Notify admin when new
users register**. Leave it off: Step 10 shows that this site sends no mail.

## Step 2: Register as an attendee

In the private window, open <http://localhost:3000/user/register>. **Create new
account** asks for a username, an email address and a password twice. Fill it
in:

| Field | Value |
| :- | :- |
| Username | `attendee_dan` |
| Email address | `dan@attendee.example` |
| Password | `dan-attendee-pw-2026` |
| Confirm password | `dan-attendee-pw-2026` |

The browser refuses a password shorter than 12 characters before anything is
sent. Click **Create new account**:

> Thank you for applying for an account. Your account is currently pending
> approval by the site administrator.

![The registration page after applying, pending approval](images/part-06/register-pending.png)

The account exists, blocked. Try to sign in as `attendee_dan` at `/user/login`:
the page says "Invalid username or password", the same words as for a wrong
password, so that nobody can learn which accounts exist. You cannot sign in
until an administrator activates you.

Registration is limited to 3 attempts an hour from one address, and a form
that fails validation counts as one. After three tries, the fourth gets "Too
many requests" and you wait an hour.

With **Open** selected the result would be much the same on this site. The
kernel again creates the account blocked, until the visitor follows a link in a
verification mail, and this site has no mail server, so the page says:

> Registration successful! However, we were unable to send the verification
> email. Please contact the site administrator to activate your account.

Either way, on a site with no mail an administrator lets each new member in.

## Step 3: Approve the account

Back in the admin window, open **People > Users** (`/admin/people`).
`attendee_dan` is listed with the status **Blocked**.

![The users list with attendee_dan blocked](images/part-06/people-blocked.png)

There is no separate approval queue. An account waiting for approval shows as
Blocked, the same as one you blocked yourself, so the blocked accounts in this
list are the queue.

Click **Edit attendee_dan**. Under **Status and permissions**, tick
**Active** ("Blocked users cannot log in.") and click **Save changes**. You are
back on the list, and Dan is Active.

![Dan's account with Active ticked](images/part-06/user-active.png)

Leave the roles alone. Every signed-in account holds **authenticated user**,
and Ritrovo's grants on that role are what an attendee needs:

```yaml
permissions:
- access content
- search content
- create content
- edit own content
- edit own comments
- manage own subscriptions
- post comments
- use ai
- use ai chat
- use filtered_html
- view own profile
```

That is `demo/config/role.00000000-0000-0000-0000-000000000002.yml`. It grants
posting comments and editing your own, but not deleting them.

In the private window, sign in as `attendee_dan` / `dan-attendee-pw-2026`. It
works now.

## Step 4: The attendee's pages

Dan's header has two links about him.

**Account** opens `/user/profile`, the kernel's account page: username, email
address and timezone, how Dan wants to be told of things, a password change,
**Download my data (JSON)** (once an hour), API tokens, and **Delete my account**.

**Your profile** opens `/user/bio`, which Ritrovo's `ritrovo_forms` plugin adds:
a short bio, which only Dan sees for now, and a link to the conferences Dan
follows. In **About you**, type:

```text
Rust developer in Lyon. First EuroRust this year.
```

Click **Save profile**. The page says "Your profile has been saved." and shows
the text under **How it will read**.

![Dan's profile page with the saved bio](images/part-06/bio.png)

## Step 5: Sign in with a passkey

A passkey lets a member sign in with their device instead of a password. Still
as Dan, open <http://localhost:3000/user/passkeys>. Nothing links here yet, so
type the address.

![The passkeys page, before a passkey is added](images/part-06/passkeys.png)

Under **Name this device (optional)**, type `laptop` and click **Register a
passkey**. Your browser or password manager asks you to confirm, and the
passkey appears under **Your passkeys**.

A passkey belongs to one site address, and the kernel takes that address from
`SITE_URL`. You have not set it, so it is the default,
`http://localhost:3000`, the address you open. If you open the site at any other
address, the browser's address and `SITE_URL` differ and the passkey is
refused; set `SITE_URL` to the address in your browser. Part 8 sets `SITE_URL`
explicitly, as a public site must.

Click **Logout**, open `/user/login`, type `attendee_dan` in **Username or
e-mail address**, and click **Sign in with a passkey**. The kernel asks for the
username first because its passkeys are tied to an account rather than offered
by the browser on their own. Confirm on your device, and you are Dan again, with
no password typed. The **Password** section on the passkeys page can remove the
password once a member has another way back in; leave Dan's.

Now open `/user/sessions`. **Active sessions** lists every device signed in to
the account, with its IP address, when it signed in and when it was last
active. The browser you are using is marked "(this device)".

![Dan's active sessions](images/part-06/sessions.png)

**Rename** gives a session a name you recognise. **Sign out everywhere else**
ends every session but this one, which is what a member does after losing a
phone.

## Step 6: Set how comments work

Comments come from the kernel's `trovato_comments` plugin, which is on by
default. Each content type has its own settings. As `admin`, open
**Structure > Content types**, edit **Conference**
(`/admin/structure/types/conference/edit`), and find **Comment settings**:

| Setting | Choices | Ritrovo's |
| :- | :- | :- |
| Comments | Open; Closed: shown, no new comments; Hidden: not shown, no new comments | Open |
| Display mode | Threaded: replies under the comment they answer; Flat: every comment in date order | Threaded |
| Display order | Oldest first; Newest first | Oldest first |
| Comments per page | a number | 50 |

![The comment settings on the conference type](images/part-06/type-comment-settings.png)

Ritrovo's `item_type.conference.yml` sets none of these, so the kernel's
defaults apply, and they suit a conference. Leave them.

The **Basic Page** type has the same defaults, which leave comments open on
every page. Open <http://localhost:3000/> signed out: under the welcome text is
"Comments", "No comments yet. Be the first to comment!" The front page and the
footer pages (About, Contact, Data sources, Privacy) are pages, and Ritrovo
leaves comments open on them. Edit the page type
(`/admin/structure/types/page/edit`), set **Comments** to **Hidden: not shown,
no new comments**, and click **Save content type**. The front page loses its
empty thread.

### Add a rating to comments

A comment has a subject and a body. You can give it fields of your own, so that a
comment on a conference also says how good it was. This is an addition you can
skip: the rest of the part works without it, and its pictures show comments
without a rating.

The fields belong to a comment type. Every content type starts with the one
named **Comment**, so make another and leave the pages' comments as they are:

1. Open **Structure > Content types** and click **Add comment type**. Name it
   `Review`, with the machine name `review`, and save it.
2. On its **Manage fields** screen, add a field: label `Rating`, name `rating`,
   type **Integer**. Open **Edit** beside it, tick **Required**, set the
   smallest value to 1 and the largest to 5, and save.
3. Edit **Conference**, and under **Comment settings** choose **Review** as the
   **Comment type**. Save.

The comment form on every conference now asks for a **Rating** under the comment.
Type 6 and post it: the form comes back with what you typed and says, beside the
field, "Rating must be at most 5." Type 4 and the thread shows the rating under
the comment.

![A comment form refusing a rating of 6](images/part-06/comment-rating-refused.png)

Comments made before the change have no rating. They stay in the thread and
their authors can still edit them. To go back, choose **Comment** again: the
reviews keep their ratings, and new comments have none.

## Step 7: Post, reply and edit

In Dan's window, open <http://localhost:3000/conferences/eurorust-2027>. Below
the conference is **Add a Comment**. In **Your comment**, type:

```text
Is anyone else coming from Lyon? Happy to share a train.
```

Leave **Subject (optional)** empty: a subject typed on this page is not kept.
Click **Post Comment**. The page reloads at your comment, says "Your comment was
posted." and the heading reads **Comments (1)**.

Now a second member answers. Click **Logout**, and sign in as `viewer_carol` /
`ritrovo-viewer-demo` from Part 4. Every account holds the authenticated role,
so Carol may comment too. Click **Reply** under Dan's comment. The comment form
below the thread now says "Replying to comment …" with a **Cancel** button, and
the cursor is in **Your comment**. Type:

```text
Yes! Train from Lyon Part-Dieu on the first morning. See you there.
```

Click **Post Comment**. The reply sits under Dan's comment, indented, and the
heading reads **Comments (2)**.

![The thread on EuroRust 2027: Dan's comment and Carol's reply](images/part-06/comment-thread.png)

Sign back in as Dan. His comment has **Reply** and **Edit**, and no **Delete**,
because Ritrovo grants `edit own comments` and not `delete own comments`. Click
**Edit**. **Edit comment** opens at `/comment/{id}/edit`. Change the text to:

```text
Is anyone else coming from Lyon? Happy to share a train, either day.
```

Click **Save**. Back on the conference: "Your comment has been updated."

The **Recent Comments** tile in the sidebar of `/` and of every conference page
lists the five newest published comments on Live items. Ritrovo's importer rewrites
it on each cron run, so both comments appear there within 30 seconds.

## Step 8: Moderate

As `admin`, open **Content > Comments** (`/admin/content/comments`). It lists
every comment, with its author, the item it is on, its status and when it was
posted. Filter with **Comment or author contains**, or by **Status**: Pending
review, Published, Unpublished or Spam.

![The comment moderation screen with Dan's and Carol's comments](images/part-06/admin-comments.png)

Each row has **Unpublish**, **Mark as spam**, **Edit** and **Delete**, each
named after the comment. Click **Unpublish** on Carol's reply and reload the
conference page in Dan's window: the reply is gone from the thread. The **Recent
Comments** tile drops it at the next cron run, within 30 seconds. Its row on the
moderation screen now offers **Approve**; click it, and the reply is back.

Below the list, **Comment settings** sets how new comments arrive. **New
comments** is **Publish immediately** or **Hold for review**. With Hold for
review, a new comment waits as Pending review until a moderator publishes it,
unless its author holds `skip comment approval` or already has three approved
comments. Ritrovo sets nothing here, so the kernel's default, Publish
immediately, applies; leave it. Editors and publishers can moderate, because
Ritrovo grants both roles `administer comments`.

**E-mail content authors about new comments** is ticked. On this site it does
nothing, for the reason in Step 10.

## Step 9: Follow a conference

Ritrovo's `ritrovo_notify` plugin lets a member keep a list of conferences they
follow. Nothing on the conference page links to it yet, so you reach it by
address.

You need the conference's id. Open **Content > Content** (`/admin/content`),
type `EuroRust 2027` into **Title contains**, and click through to its edit
form: the address bar reads `/admin/content/<id>/edit`. That `<id>` is the one
you need.

As Dan, open **Your profile** (`/user/bio`) and click **Your subscriptions**.
The address is `/user/{Dan's id}/subscriptions`, and the page says "You are not
following any conferences yet." Add `?conference=` and the conference id to the
end of that address, and open it:

```text
http://localhost:3000/user/<Dan's id>/subscriptions?conference=<EuroRust's id>
```

The page now offers **EuroRust 2027** with a **Subscribe** button. Click it:

> You are now subscribed to EuroRust 2027.

![Dan's subscriptions, following EuroRust 2027](images/part-06/subscriptions.png)

EuroRust 2027 is in the list, with **Unsubscribe** beside it. A member sees only
their own list: Dan opening another member's address gets "You can only see your
own subscriptions." The **My Subscriptions** tile in the sidebar, shown only to
signed-in members, links to `/user/bio#subscriptions`, the way back to this
list.

The list is all `ritrovo_notify` does. It sends no mail. Its page says you will
be told there when a followed conference changes, but nothing in
`ritrovo_notify` writes those notices. The kernel can mail a member from a
plugin: a plugin that lists `mail` in `host_interfaces` and declares
`mail_users = true` under `[capabilities]` calls `host::mail_send_to_user` with
a member's id, and the kernel looks up the address
([Mailing a member](../plugin-development.md#mailing-a-member)). Ritrovo does
not use it yet.

## Step 10: Mail

Open **Configuration > Site settings** again and scroll to **Email delivery**.
It is read-only:

![The read-only Email delivery panel: SMTP host not configured](images/part-06/email-delivery.png)

> Set in the server environment (SMTP_HOST, SMTP_PORT, SMTP_ENCRYPTION,
> SMTP_FROM_EMAIL, SMTP_USERNAME, SMTP_PASSWORD) and read at startup; change
> them there and restart the server.

**SMTP host** reads "not configured: mail is not sent". Click **Send test email**:

```text
Error: Email service is not configured. Set the SMTP_HOST environment variable and restart the server.
```

The kernel builds its mail service only when `SMTP_HOST` is set. Without it,
the kernel sends nothing and queues nothing for later. The outbox table that
the mail workers drain stays empty, and no admin screen shows it.

So on this site no verification mail goes to a new member, no notice of a new
registration goes to you, and no comment notice goes to a content's author.
When a member deletes their account, the kernel says a confirmation will follow
by mail, and it sends none.

To send mail, recreate the kernel container as in Part 2 with `SMTP_HOST` and
the other variables set to your mail provider's values. `SMTP_PORT` defaults to
587 and `SMTP_ENCRYPTION` to `starttls`. The kernel builds links in mail from
`SITE_URL`, which Part 8 sets.

> **Do it this way.** Set registration with `user_registration` (`open`,
> `approval` or `admin_only`), not the old `allow_user_registration` key, and
> keep it in your config set
> ([Part 10: configuration](part-10-best-practices.md#configuration)). Keep
> `SITE_URL` equal to the address people use, or passkeys and mailed links break
> ([Part 10: security](part-10-best-practices.md#security)). Give a plugin
> `mail_users` only when it mails members
> ([Part 10: plugins](part-10-best-practices.md#plugins)).

[Part 7](part-07-going-global.md) serves the site to Italian visitors in Italian.
