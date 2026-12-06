# Privacy and consent: what a Trovato site and a hosted network must do

**Status:** Design and plan (B477). No code yet; section 9 is the ordered plan.
**Read against:** `origin/main` at `ddfc48d3`, with every in flight piece it
names checked on 2026-12-06.
**Related:** [slots.md](slots.md) (`privacy.consent`),
[hosted-tenancy.md](hosted-tenancy.md) (blogs by host name),
[../privacy/account-deletion.md](../privacy/account-deletion.md),
[../deployment/cdn.md](../deployment/cdn.md).

> **Not legal advice.** This page reads the law so that Trovato's defaults are
> right and its features are the ones the law asks for. It does not replace a
> lawyer for any particular site, and it does not write any site's privacy
> notice.

## 1. The answer in short

A stock Trovato site is close to needing no consent banner at all. It sets one
cookie, the session cookie, and only when a visitor signs in or opens a page
with a form; that cookie is strictly necessary and exempt from consent
everywhere this page looked. The one thing a stock public page does that it
should not is fetch its fonts from Google, which sends every visitor's address
to a third party with no lawful basis; self hosting the fonts removes it.

So the default is: **no banner, a privacy notice reachable from every page, and
nothing third party until the site adds it.** A banner appears on a blog only
when that blog adds a script or embed that needs consent, and then it is a
small built in one that offers reject as plainly as accept. Accounts rest on
contract, not consent, so registration gets a link to the notice, not an "I
agree" checkbox. On a hosted network each blog is its own controller with its
own notice and its own choices; the network operator owes processor terms and a
notice for the network account, not a consent layer.

The rest of this page is the evidence (sections 2 to 5), the model for many
blogs on one install (sections 6 and 7), and the plan (sections 8 and 9).

## 2. What Trovato stores and sends today

Read from the code at `ddfc48d3` and confirmed on a local kernel with a
headless browser (section 2.4 says how).

### 2.1 Cookies

| Name | Purpose | Lifetime | Attributes | Set for whom, and when |
|---|---|---|---|---|
| `id` | The session: signed in user, CSRF tokens, flash messages, stage, passkey and recovery ceremonies, external login state (`crates/kernel/src/session.rs:1-25`) | 24 hours after the last request (`Max-Age=86400`, renewed on use; `DEFAULT_SESSION_EXPIRY_HOURS`) | `HttpOnly`; `Secure` unless `COOKIE_SECURE=never`; `SameSite=Strict` unless `COOKIE_SAME_SITE` relaxes it; no `Domain`, so host only | **Signed in and admin:** always. **Anonymous:** only on a page that mints a CSRF token: the login, registration, password reset and recovery pages, a 403 page (it embeds the login form), any page that draws the login tile, the unsubscribe page, every request to a plugin route (for example `/contact`, `/groups`) and the start of a passkey or external login. Never on an ordinary item, listing, search or 404 page. |

There is no other cookie. Plugins cannot set one (the kernel sets only
`Content-Type` on a plugin's response, `crates/kernel/src/routes/plugin_api.rs`),
and no in tree plugin or template writes `document.cookie`. The login form's
"Remember me" box is stored in the session and never read
(`REMEMBER_ME_SESSION_EXPIRY_DAYS` is dead code), so no long lived login cookie
exists.

The session itself lives in Redis. Besides the keys above, a signed in session
is indexed with its IP address and user agent for the "your devices" list
(`crates/kernel/src/middleware/session_tracking.rs`). That is server side
personal data for the notice, not browser storage.

### 2.2 Browser storage

| Key | Store | Purpose | Who |
|---|---|---|---|
| `puck-sidebar-widths` | `localStorage` | Sidebar widths in the page builder editor, from the bundled editor (`static/js/page-builder-editor.js`) | Editors using the page builder, which is off by default |

No `sessionStorage`, IndexedDB, Cache API or service worker anywhere in
`static/`, `templates/` or `plugins/`.

### 2.3 Requests to third parties

| Destination | What triggers it | Who | What it sends |
|---|---|---|---|
| `fonts.googleapis.com`, `fonts.gstatic.com` | `@import` at the top of `static/css/theme.css`, linked on every page of the stock theme (`templates/base.html`) | **Every visitor** of a stock themed page, anonymous or not | IP address, user agent, referring page |
| `cdn.jsdelivr.net` | Eight pinned Editor.js scripts in the `block_editor` library (`crates/kernel/src/form/assets.rs`) | Editors on a form with a Blocks field | IP address, user agent |
| `www.youtube-nocookie.com` | The page builder's YouTube component (`templates/pb/you-tube-embed.html`), an iframe with no click to load | Visitors of a page using that component | Today nothing: the CSP has no `frame-src`, so the frame is blocked |
| `youtube.com`, `player.vimeo.com` | Block editor embed blocks (`crates/kernel/src/content/block_render.rs`), an iframe of the URL as given | Visitors of an item with an embed block | Today nothing, blocked by the same CSP |
| `challenges.cloudflare.com` | `trovato_captcha` verifies a Turnstile token **from the server** | Nobody's browser: the widget script is not loaded by any code yet | n/a |

Not present anywhere: analytics or tag managers, advertising, social buttons,
Gravatar, maps, unpkg, cdnjs, or any AI provider called from the browser. The
search page loads Pagefind and `scolta.js` from the site itself; its AI expand,
summary and follow up calls go to the site's own `/api/v1/search/*`, and the
kernel calls the AI provider from the server. Search statistics are reported
with `navigator.sendBeacon` to the site itself and stored per day with no IP,
account, session, user agent or referrer
(`crates/kernel/migrations/20261122000001_create_search_analytics.sql`). The
update check is one server side request to GitHub with no site data.

The Content-Security-Policy is one fixed string built at startup
(`crates/kernel/src/middleware/security_headers.rs`):
`default-src 'self'; script-src 'self' 'wasm-unsafe-eval' https://cdn.jsdelivr.net; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; img-src 'self' data:; font-src 'self' https://fonts.gstatic.com; connect-src 'self'; frame-ancestors 'none'`.
It is the reason no third party frame or script can load today, and the reason
the Google Fonts origins are allowed.

### 2.4 How this was confirmed

A local kernel on `ddfc48d3` (`trovato migrate`, `trovato install`, one page
created, `trovato serve` on `http://localhost:3477` with `COOKIE_SECURE=never`),
then a Playwright script that recorded every cookie with its attributes, every
`localStorage` and `sessionStorage` key, every `Set-Cookie` response and every
request to a host other than the site, on these pages:

| Visitor | Pages | Cookies | Storage | Third party requests |
|---|---|---|---|---|
| Anonymous | `/`, an item, `/search?q=…` | none | none | Google Fonts on each |
| Anonymous | `/user/login`, `/user/register` (a 403 with the login form when registration is closed), `/contact` | `id`, `Max-Age=86400`, `HttpOnly`, `SameSite=Strict` | none | Google Fonts on each |
| Signed in member | `/`, an item, the profile, search | `id` (new value after login) | none | Google Fonts on each |
| Administrator | `/admin`, content list, add and edit forms, people, site settings | `id` | none | none on admin pages (the admin theme does not load the stock stylesheet) |

The same run with `trovato_search`, `trovato_contact` and
`trovato_page_builder` enabled added nothing third party: the search page's
scripts are same origin.

## 3. What the law says

Each claim below links its primary source. Where a point is unsettled the text
says so and gives the conservative default.

LEGAL_SECTIONS_PLACEHOLDER
