# Privacy and consent: what a Trovato site and a hosted network must do

**Status:** Design and plan (B477). Section 9 is the ordered plan and says what is
built: P1 (BG44) and P3a (B479p3a).
**Read against:** `origin/main` at `ddfc48d3`, with every in flight piece it
names checked on 2026-12-06.
**Related:** [slots.md](slots.md) (`privacy.consent`),
[hosted-tenancy.md](hosted-tenancy.md) (sites by host name),
[../privacy/account-deletion.md](../privacy/account-deletion.md),
[../deployment/cdn.md](../deployment/cdn.md).

> **Not legal advice.** This page reads the law so that Trovato's defaults are
> right and its features are the ones the law asks for. It does not replace a
> lawyer for any particular site, and it does not write any site's privacy
> notice.

## 1. The answer in short

A stock Trovato site is close to needing no consent banner at all. It sets one
cookie, the session cookie. For a signed in member and on a page with a form
it is strictly necessary and exempt from consent everywhere this page looked.
Two details fall outside that exemption today and are fixed by P2: plugin
routes set it for anonymous visitors even when the page has no form, and it
lasts 24 hours rather than ending with the browser session. The one thing a
stock public page does that it should not is fetch its fonts from Google, which sends every visitor's address
to a third party; a German court found no lawful basis for exactly that,
since the fonts can be served locally (one regional judgment, section 4,
R4). Self hosting the fonts removes it.

So the default is: **no banner, a privacy notice reachable from every page, a
"Don't count my searches" switch on the search page, and nothing third party
until the site adds it.** Embedded videos wait for a click. A banner appears on
a site only when that site adds a script that needs consent, and then it is a
built in one that offers reject as plainly as accept. Accounts rest on
contract, not consent, so registration gets a link to the notice, not an "I
agree" checkbox. On a hosted network each site is its own controller with its
own notice and its own choices; the network operator owes processor terms and a
notice on the main site for the accounts there, not a consent layer.

The rest of this page is the evidence (sections 2 to 5), the model for many
sites on one install (sections 6 and 7), and the plan (sections 8 and 9).

## 2. What Trovato stores and sends today

Read from the code at `ddfc48d3` and confirmed on a local kernel with a
headless browser (section 2.4 says how).

### 2.1 Cookies

| Name | Purpose | Lifetime | Attributes | Set for whom, and when |
|---|---|---|---|---|
| `id` | The session: signed in user, CSRF tokens, flash messages, stage, passkey and recovery ceremonies, external login state, a language override, the device id for the devices list, and a signed in member's AI chat turns (the `SESSION_*` keys in `routes/auth.rs`, `services/session_registry.rs`, `routes/api_chat.rs` and others; `crates/kernel/src/session.rs:1-25`) | 24 hours after the last request (`Max-Age=86400`, renewed on use; `DEFAULT_SESSION_EXPIRY_HOURS`) | `HttpOnly`; `Secure` unless `COOKIE_SECURE=never`; `SameSite=Strict` unless `COOKIE_SAME_SITE` relaxes it; no `Domain`, so host only | **Signed in and admin:** always. **Anonymous:** only on a page that mints a CSRF token: the login, registration, password reset and recovery pages, a 403 page (it embeds the login form), any page that draws the login tile, the unsubscribe page, every request to a plugin route (for example `/contact`, `/groups`) and the start of a passkey or external login. Never on an ordinary item, listing, search or 404 page. |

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
| `www.youtube-nocookie.com` | The page builder's YouTube component (`templates/pb/you-tube-embed.html`), an iframe with no click to load | Visitors of a page using that component | Today nothing: the CSP has no `frame-src`, so the frame is blocked |
| `youtube.com`, `player.vimeo.com` | Block editor embed blocks (`crates/kernel/src/content/block_render.rs`), an iframe of the URL as given | Visitors of an item with an embed block | Today nothing, blocked by the same CSP |
| `challenges.cloudflare.com` | `trovato_captcha` verifies a Turnstile token **from the server** | Nobody's browser: the widget script is not loaded by any code yet | n/a |
| `tile.openstreetmap.org`, or the tile server `MAP_TILE_URL` names | A map (B627): the `map` look, or a plugin's page with the map markup, when the map comes near the window (`static/js/behaviours/map.js`, [display.md](display.md), "Maps") | Visitors of a page with a map, and only of such a page | IP address, user agent, the page's origin as `Referer` (the policy is `strict-origin-when-cross-origin`), and which tiles are asked for, which tells the server roughly where on the map the visitor looked |

Not present anywhere: analytics or tag managers, advertising, social buttons,
Gravatar, unpkg, cdnjs, or any AI provider called from the browser. The
search page loads Pagefind and `scolta.js` from the site itself; its AI expand,
summary and follow up calls go to the site's own `/api/v1/search/*`, and the
kernel calls the AI provider from the server. Search statistics are reported
with `navigator.sendBeacon` to the site itself and stored per day with no IP,
account, session, user agent or referrer
(`crates/kernel/migrations/20261122000001_create_search_analytics.sql`); the
normalised query text is kept, with email addresses and long digit runs
redacted, so a query can still name a person. Retention defaults to 90 days
and is a setting. With sentiment classification turned on (off by default),
a successful AI follow up question and the previous answer are sent to the
site's AI provider for classification (`routes/api_search.rs`). The
update check is one server side request to GitHub with no site data.

The Content-Security-Policy is one fixed string built at startup
(`crates/kernel/src/middleware/security_headers.rs`):
`default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'`.
It is the reason no third party frame or script can load today. The Editor.js
files are served by the site itself (`static/js/vendor/editorjs/`, B364). Two
response extensions add a source. A page with a map gets the tile server's
origin in `img-src` (`MapPolicy`), and no other page does, a page cache hit
included; Leaflet itself is served from the site (`static/vendor/leaflet/`).
The OAuth consent page gets its client's registered redirect origin in
`form-action` (`FormActionOrigin`), so the browser follows the answer back to
that client; it names no source the browser loads from. A third extension
adds a second policy, `sandbox`, to a plugin's raw HTML, SVG or XML answer
(`SandboxedDocument`), which only narrows it. Two settings change that: `CSP_REPORT_ONLY`
stops enforcing the policy, so the YouTube and Vimeo frames above would load,
and `CSP_REPORT_URI` makes browsers send violation reports to whatever address
it names. An operator who sets either owes it a line in the notice.

The server also sends personal data to outside services a notice must name as
recipients, none of them from the browser: the site's AI provider for search
expansion, summaries, follow ups and the members' chat; the mail provider
(SMTP or `trovato_mail_postmark`); the CDN purge API (it receives URLs, not
visitors' data); and, when a member signs in with an outside account, the OIDC
or OAuth provider the browser is sent to (`trovato_oidc_login`).

### 2.3a Maps and the tile server (B627)

A map is drawn in the visitor's browser from tiles, small images of the map,
that the browser asks the tile server for directly: OpenStreetMap's own
(`https://tile.openstreetmap.org`) unless the operator names another with
`MAP_TILE_URL`, or none when that setting is empty, which switches maps off
for the install ([display.md](display.md), "Maps"). So a page with a map
sends the visitor's IP address, user agent and the site's origin to the tile
server, and the tiles asked for say which part of the map the visitor looked
at. A page without a map sends nothing: only a page that draws one has the
tile server in its policy, and a map below the fold asks for no tile until
the visitor scrolls near it. The kernel neither proxies nor stores tiles.
OpenStreetMap's tile servers are run by the OpenStreetMap Foundation under
its own privacy policy (<https://osmfoundation.org/wiki/Privacy_Policy>).

There is no consent mechanism for third party content on `main` to register
the tile server with: the gated scripts and "external media" choice of
section 8.1 are designed, not built. When they are, the tile server is an
"external media" source like an embedded video, and a map is drawn only after
that choice; until then a site that needs consent for it (section 3.1, third
party content) should not use maps, or should set `MAP_TILE_URL` empty.

One sentence a site owner can put in the privacy notice:

> Pages that show a map load the map's images from OpenStreetMap's tile
> servers (or the tile service we name here), which receive your IP address
> and browser details when your browser asks for them; the OpenStreetMap
> Foundation's privacy policy applies to that data.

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

### 3.1 European Union and EEA: two laws, applied in order

Two rules apply to a website, one after the other.

**First, the device rule (ePrivacy Directive, Article 5(3)).** Storing anything
on a visitor's device, or reading anything from it, needs the visitor's consent
after clear information, unless it is "strictly necessary in order for the
provider of an information society service explicitly requested by the
subscriber or user to provide the service"
([Directive 2002/58/EC as amended, Art. 5(3)](https://eur-lex.europa.eu/legal-content/EN/TXT/?uri=CELEX:02002L0058-20091219);
the amendment and its Recital 66 in
[Directive 2009/136/EC](https://eur-lex.europa.eu/eli/dir/2009/136/oj)).
Italy writes the same rule as Article 122 of its privacy code
([D.Lgs. 196/2003, art. 122](https://www.normattiva.it/uri-res/N2Ls?urn:nir:stato:decreto.legislativo:2003-06-30;196~art122)).

- It covers cookies and "similar technologies": `localStorage`,
  `sessionStorage`, pixels, tracking parameters in URLs, and scripts that make
  the browser send identifiers to someone
  ([EDPB Guidelines 2/2023 v2.0](https://www.edpb.europa.eu/system/files/2024-10/edpb_guidelines_202302_technical_scope_art_53_eprivacydirective_v2_en_0.pdf),
  paras 1, 33 to 37, 51, 63). Information that stays on the device and is
  never read back by the site is outside it (para 44).
- It applies whether or not the information is personal data
  ([CJEU, Planet49, C-673/17](https://eur-lex.europa.eu/legal-content/EN/TXT/?uri=CELEX:62017CJ0673),
  ruling 2; repeated in 2/2023 para 10).
- The exemptions are narrow. The Article 29 Working Party listed what is
  exempt when used for nothing else: input cookies such as a session id for
  forms, for the session "or persistent cookies limited to a few hours in some
  cases"; authentication cookies for the session; user centric security
  cookies; load balancing; and interface choices such as language
  ([WP29 Opinion 04/2012, WP194](https://ec.europa.eu/justice/article-29/documentation/opinion-recommendation/files/2012/wp194_en.pdf),
  section 5). Persistent "remember me" login cookies are **not** exempt under
  the strictly necessary criterion, but a checkbox such as "remember me (uses
  cookies)" that the user ticks is "an appropriate means of gaining consent"
  (WP194 section 3.2). First party analytics
  are not exempt either, though WP194 calls them low risk (section 4.3).
- Legitimate interest cannot replace consent for storage or access on the
  device
  ([EDPB cookie banner taskforce report, 2023](https://www.edpb.europa.eu/system/files/2023-01/edpb_20230118_report_cookie_banner_taskforce_en.pdf),
  para 24).

**Second, the data rule (GDPR).** Whatever personal data the site then
processes needs a lawful basis under Article 6 and a notice under Articles 12
to 14 ([Regulation (EU) 2016/679](https://eur-lex.europa.eu/eli/reg/2016/679/oj)).
Consent is only one of six bases. Article 6(1)(b), "necessary for the
performance of a contract to which the data subject is party or in order to
take steps at the request of the data subject prior to entering into a
contract", and 6(1)(f), legitimate interests, cover most of what a website
does for its own members. Network and information security is a legitimate
interest (Recital 49), as is preventing fraud (Recital 47).

**What valid consent needs, where consent is the basis.**

| Condition | Source |
|---|---|
| Freely given, specific, informed, unambiguous, by a clear affirmative action | GDPR Art. 4(11) |
| Before the storage or processing starts | Art. 5(3) ePD ("only allowed on condition that ... has given his or her consent"); taskforce report para 7 |
| No pre ticked boxes; silence or inactivity is not consent | GDPR Recital 32; Planet49 ruling 1; [EDPB Guidelines 05/2020 on consent v1.1](https://www.edpb.europa.eu/system/files/documents/files/file1/edpb_guidelines_202005_consent_en.pdf) para 79 |
| Scrolling or continuing to browse is not consent | 05/2020 para 86; [Garante, cookie guidelines of 10 June 2021](https://www.garanteprivacy.it/home/docweb/-/docweb-display/docweb/9677876) section 6.1 |
| Granular: a separate choice per purpose | Recital 43; 05/2020 para 44 |
| No cookie wall: access must not depend on accepting | 05/2020 paras 39 to 41. The Garante allows a wall only where an equivalent service is offered without consent, case by case (section 6.1) |
| Reject available on the same layer as accept, not harder to find or read | Taskforce report paras 8, 17, 18 (the view of "a vast majority" of authorities, not a court holding); Garante section 7.1 ("characters of the same size, emphasis and colours") |
| Closing the banner with an X keeps the defaults, so it means no | Garante section 7.1 |
| Withdrawal as easy as giving, at any time, without detriment | GDPR Art. 7(3); 05/2020 para 114; taskforce para 32 (a persistent link or small icon) |
| The request is distinguishable from other matters, in plain language | GDPR Art. 7(2) |
| The controller can demonstrate it | GDPR Art. 7(1); 05/2020 paras 106 to 108 |
| Informed: who, what for, how long each cookie lasts, whether third parties can read it | Recital 42; Planet49 ruling 3 (para 81) |

**How long a choice lasts and when to ask again.** The GDPR sets no expiry
(05/2020 para 110) and recommends refreshing "at appropriate intervals" (para
111). The Garante says a recorded choice must not be asked again unless the
processing changes, the site cannot tell a choice was made (cookies cleared),
or "at least six months have elapsed since the banner was last presented"
(section 6.2).

**Records of consent.** Article 7(1) asks the controller to be able to show
consent, but 05/2020 para 106 says not to collect more than needed to do so.
The EDPB's own example is keeping information on the session, the consent
workflow at the time and a copy of what was shown (para 108); proof is kept no
longer than needed after processing ends (para 107). The Garante lets the site
record the choice in a technical cookie and asks for "updated records of the
choices" (section 7.1). Neither requires a server side log of every anonymous
visitor's click. **Conservative default:** keep the choice, its date and the
version of the banner configuration in the visitor's own browser; keep every
version of the banner configuration and text on the server; and for a signed
in member, keep the choice server side against the account (section 6).

**Third party content embedded in a page.** A site that embeds a third party's
plugin or player, which makes the visitor's browser send data to that third
party, is a joint controller for that collection and transmission, and must
inform the visitor and, where consent is needed, obtain it for that step
([CJEU, Fashion ID, C-40/17](https://eur-lex.europa.eu/legal-content/EN/TXT/?uri=CELEX:62017CJ0040),
rulings 2 and 4, paras 85 and 106). With 2/2023 paras 33 and 34 this covers
video embeds, social buttons, maps and remotely loaded fonts alike: the page
instructs the browser to call the third party.

**The privacy notice.** Article 13 lists what must be said at the time data is
collected: who the controller is and how to reach them, the purposes and the
lawful basis for each, the legitimate interest relied on, recipients, transfers
outside the EEA and their safeguard, how long data is kept, the rights
(access, rectification, erasure, restriction, objection, portability), the
right to withdraw consent, the right to complain to a supervisory authority,
whether providing the data is required, and any automated decision making.
Article 14 adds the categories and source where data comes from elsewhere.
Article 12(1) asks for "a concise, transparent, intelligible and easily
accessible form, using clear and plain language". The Garante wants the full
notice "one click away through a link ... in the footer of any page", with a
short version in the banner when there is one, and says a site with only
technical cookies needs no banner but should mention them "on the home page or
else in the general information notice" (sections 7.1, 8.1). The EDPB endorsed
transparency guidelines say the same in general terms: a link "clearly visible
on each page" under a common word such as "Privacy" (para 11), layered notices
rather than one long page (para 35), and the first layer shown "as a data
subject fills in an online form" (para 36); changes to purposes, the
controller or how to exercise rights are told to people actively, by a message
devoted to the change, not left for them to find (paras 29 to 31)
([WP29 Guidelines on transparency, WP260 rev.01](https://ec.europa.eu/newsroom/article29/redirection/document/51025)).

**The lawful basis for an account.** An account a person asks for is a
contract: the data needed to run it rests on Art. 6(1)(b). Consent and
contract "cannot be merged and blurred" (05/2020 para 26); where processing is
necessary for the contract "consent is not the appropriate lawful basis"
(para 31); and presenting processing as based on consent while relying on
another basis "would be fundamentally unfair" (para 122), nor can a controller
swap to another basis later (para 123). Accepting terms of service is not
giving consent under Art. 6(1)(a)
([EDPB Guidelines 2/2019 on Art. 6(1)(b)](https://www.edpb.europa.eu/sites/default/files/files/file1/edpb_guidelines-art_6-1-b-adopted_after_public_consultation_en.pdf),
para 20). The contract basis is read narrowly: only processing "objectively
indispensable" for the service
([CJEU, Meta v Bundeskartellamt, C-252/21](https://eur-lex.europa.eu/legal-content/EN/TXT/?uri=CELEX:62021CJ0252),
para 98; 2/2019 para 25). So the account needs a notice at sign up, not a
consent checkbox. Extras that are not needed for the account (marketing mail,
tracking) need their own basis, usually consent, asked separately.

**Children.** Where consent is the basis for an information society service
offered directly to a child, the age is 16 unless a member state lowers it
(GDPR Art. 8(1)); Italy sets 14
([D.Lgs. 196/2003, art. 2-quinquies](https://www.normattiva.it/uri-res/N2Ls?urn:nir:stato:decreto.legislativo:2003-06-30;196~art2quinquies)).
This matters to Trovato only for consent based extras; the account itself rests
on contract.

**Controllers and processors on a hosted network.** A hosting provider that
processes data for a customer and not for its own purposes is a processor, and
an Article 28 contract must be in place
([EDPB Guidelines 07/2020 on controller and processor v2.1](https://www.edpb.europa.eu/system/files/2023-10/EDPB_guidelines_202007_controllerprocessor_final_en.pdf),
para 40 and the hosting example after it; the standardised cloud example). A
processor that decides purposes of its own becomes a controller for that
processing (GDPR Art. 28(10); 07/2020 para 81). Article 28(3) lists the
contract's terms: documented instructions, confidentiality, security,
sub-processors only with authorisation, help with data subject requests, help
with security and breaches, deletion or return at the end, and audits. Where
two parties decide purposes together they are joint controllers and must
publish the essence of their arrangement (Art. 26).

**Records of processing.** Article 30 asks controllers and processors to keep
a record of processing. The exemption for organisations under 250 people does
not apply when processing "is not occasional" (Art. 30(5)), and running a
member site is not occasional. **Conservative default:** every site and the
network operator keep one; section 7 gives its starting rows.

**Opt out signals.** Article 21(5) lets a person object "by automated means
using technical specifications" in the context of information society
services. A Berlin regional court held a Do Not Track signal is such an
objection
([LG Berlin, 16 O 420/19, 24 August 2023](https://www.vzbv.de/sites/default/files/2023-10/Teil-%20und%20Schlussurteil_LG%20Berlin_24.08.2023.pdf),
p. 17; not final). No EU authority has ruled on Global Privacy Control.
**Conservative default:** treat `Sec-GPC: 1` as a refusal of every optional
category, never as consent to anything.

**Pending change.** The Commission's Digital Omnibus proposal of November 2025
would move cookie rules for personal data into the GDPR with more exemptions
and machine readable consent signals. It was still in Council negotiation in
2026 ([Council document ST 9773 2026](https://data.consilium.europa.eu/doc/document/ST-9773-2026-INIT/en/pdf)).
Nothing here relies on it; the plan meets today's rule and would only get
simpler under the proposal.

### 3.2 Italy: the Garante's rules for the first hosted sites

Italy applies the EU rules above through article 122 of its code, and the
Garante's 2021 guidelines add specifics that a banner must meet
([Garante, doc. web 9677876](https://www.garanteprivacy.it/home/docweb/-/docweb-display/docweb/9677876)):

- By default no cookie other than technical ones is placed, and every optional
  choice starts as refused (section 7.1).
- The banner has an X in its top right that closes it and keeps the defaults,
  so continuing without consenting is as easy as consenting (section 7.1).
- The banner carries the short notice; the full notice is linked from every
  page's footer (sections 7.1, 8.1).
- A choice is not asked again for at least six months unless something
  changes (section 6.2).
- Analytics count as technical, and so need no consent, when they cannot
  single out a person and are used only for aggregate statistics about one
  site, and the provider does not combine or pass on the data; masking at least
  the fourth part of an IPv4 address is named as one such measure (section 7.2).
- The notice must give at least the coding criteria of the identifiers, so a
  reader can tell technical cookies from analytics and profiling ones
  (section 8.2).
- The banner must warn that closing it with the X keeps the defaults, must
  interrupt browsing perceptibly, and the way back to the choices is a link
  such as "Change your mind on cookies" (section 7.1).
- A US analytics provider without transfer safeguards was found unlawful in
  2022 ([Garante, doc. web 9782890](https://www.garanteprivacy.it/home/docweb/-/docweb-display/docweb/9782890));
  the EU to US adequacy decision of 2023 has since changed the transfer
  analysis for recipients certified under the EU to US Data Privacy Framework
  ([Commission Implementing Decision (EU) 2023/1795](https://eur-lex.europa.eu/eli/dec_impl/2023/1795/oj)),
  so this is a reason to prefer no third party analytics, not a ban.

### 3.3 France: where the CNIL goes further on analytics

The CNIL exempts audience measurement from consent when it is strictly limited
to measuring the site's own audience for the publisher alone, yields only
anonymous statistics, does not track the person across sites and is not passed
to third parties
([CNIL guidelines, délibération 2020-091](https://www.cnil.fr/sites/cnil/files/atoms/files/lignes_directrices_de_la_cnil_sur_les_cookies_et_autres_traceurs.pdf),
art. 5 para 51). Its recommendation wants "tout accepter" and "tout refuser" as
two buttons at the same level and format (para 32), and recommends a tracker
lifetime of 13 months and data retention of 25 months for such tools (para 50)
([CNIL recommendation, délibération 2020-092](https://www.cnil.fr/sites/cnil/files/atoms/files/recommandation-cookies-et-autres-traceurs.pdf);
[CNIL audience measurement page](https://www.cnil.fr/fr/cookies-solutions-pour-les-outils-de-mesure-daudience)).
Trovato's search statistics are built to these conditions: no device storage,
no identifier for the visitor, daily aggregates for one site, kept 90 days by
default. Two caveats: the query text can itself contain a name, so the
statistics are personal data to that extent and belong in the notice; and the
retention is a setting a site can raise, which it should keep within the
CNIL's 25 months.

### 3.4 United Kingdom: the same rule, four more exemptions since February 2026

PECR regulation 6 forbids storage or access on a device "subject to Schedule
A1" ([PECR reg. 6](https://www.legislation.gov.uk/uksi/2003/2426/regulation/6)),
substituted by the Data (Use and Access) Act 2025 section 112 and in force
since 5 February 2026
([DUAA 2025 s. 112](https://www.legislation.gov.uk/ukpga/2025/18/section/112)).
[Schedule A1](https://www.legislation.gov.uk/uksi/2003/2426/schedule/A1)
exempts what is strictly necessary for a service the user requested,
including security (para 4); statistics "about how a website ... is used with a
view to making improvements", if not shared except with a helper and the user
has "a simple means of objecting" and does not object (para 5); adapting the
site's appearance or function to the user's preferences, on the same terms
(para 6); and emergency assistance (para 7). The ICO says reject must be as
easy as accept, non exempt technologies must not be on by default, there is no
strictly necessary advertising, and a browser setting alone is not enough to
show a person does not object
([ICO guidance on storage and access technologies, 2026](https://ico.org.uk/for-organisations/direct-marketing-and-privacy-and-electronic-communications/guidance-on-the-use-of-storage-and-access-technologies/)).
UK GDPR transparency still applies to data processed under an exemption.
Sites likely to be used by children in the UK are also under the ICO's age
appropriate design code
([Data Protection Act 2018 s. 123](https://www.legislation.gov.uk/ukpga/2018/12/section/123)).

**What this means for search statistics.** The UK exemption needs a simple
way to object. In the EU the beacon makes the browser send what the visitor
typed, which is "gaining access" under Art. 5(3) (2/2023 paras 33, 44); Italy
and France treat minimised statistics as exempt, but WP194 does not (s. 4.3,
which expects "a user friendly mechanism to opt out" for its low risk view),
and since the statistics rest on legitimate interest the visitor may object
under GDPR Art. 21(1). So every site gets the same "Don't count my searches"
switch (P5).

### 3.5 United States: notice everywhere, opt out where data is sold or shared

There is no US rule like Article 5(3). What reaches a Trovato site:

- **California's privacy policy law (CalOPPA)** asks any commercial site that
  collects personally identifiable information from California residents to
  post a privacy policy conspicuously, including how it responds to Do Not
  Track signals and whether other parties may track visitors across sites
  ([Cal. Bus. & Prof. Code 22575(a), (b)(5), (b)(6)](https://leginfo.legislature.ca.gov/faces/codes_displaySection.xhtml?lawCode=BPC&sectionNum=22575)).
  An email address is such information
  ([22577(a)(3)](https://leginfo.legislature.ca.gov/faces/codes_displaySection.xhtml?lawCode=BPC&sectionNum=22577)),
  so any Trovato site with accounts or a contact form that Californians use is
  covered. Rhode Island, with no threshold, requires any commercial website
  that sells such information to say what it collects and to whom it sells
  ([R.I. Gen. Laws 6-48.1-3, archived copy](https://web.archive.org/web/20261012112731/https://webserver.rilegislature.gov/Statutes/TITLE6/6-48.1/6-48.1-3.htm)).
- **The CCPA** applies only to a "business": over US$25,000,000 in annual
  revenue as adjusted (US$26,625,000 from 1 January 2025), or buying, selling
  or sharing the personal information of 100,000 or more consumers or
  households a year, or earning half its revenue from selling or sharing
  ([Cal. Civ. Code 1798.140(d)](https://leginfo.legislature.ca.gov/faces/codes_displaySection.xhtml?lawCode=CIV&sectionNum=1798.140);
  [CPPA adjustment](https://www.cppa.ca.gov/regulations/cpi_adjustment.html)).
  A business that "sells" or "shares" (for cross context behavioural
  advertising, 1798.140(k), (ad), (ah)) must honour opt outs
  ([1798.120](https://leginfo.legislature.ca.gov/faces/codes_displaySection.xhtml?lawCode=CIV&sectionNum=1798.120),
  [1798.135](https://leginfo.legislature.ca.gov/faces/codes_displaySection.xhtml?lawCode=CIV&sectionNum=1798.135)),
  including an opt out preference signal such as Global Privacy Control, "for
  that browser or device" and, if known, for the consumer, overriding a stored
  setting that allows sale or sharing, with a later absence of the signal not
  counting as consent; from 2026 it must also show whether it honoured it
  ([11 CCR 7025(b), (c)(1), (c)(3), (c)(5), (c)(6)](https://cppa.ca.gov/regulations/pdf/ccpa_statute_eff_20260101.pdf)).
  Letting third parties place tracking code was treated as a sale in the
  Attorney General's Sephora settlement
  ([press release, 2022](https://oag.ca.gov/news/press-releases/attorney-general-bonta-announces-settlement-sephora-part-ongoing-enforcement)).
  Browsers must offer such a signal from January 2027
  ([CPPA on AB 566](https://cppa.ca.gov/announcements/2025/20251008_2.html)).
  The signal is the `Sec-GPC: 1` request header and
  `navigator.globalPrivacyControl` ([W3C GPC draft](https://www.w3.org/TR/gpc/),
  sections 3.3 and 3.4).
- **Other state laws** follow the same pattern with their own thresholds, and
  many require honouring a universal opt out signal; Colorado has since 1 July
  2024 ([SB21-190, C.R.S. 6-1-1306(1)(a)(IV)(B), archived copy](https://web.archive.org/web/20261204013226/https://content.leg.colorado.gov/sites/default/files/2021a_190_signed.pdf)),
  and its Attorney General recognises GPC ([coag.gov](https://coag.gov/opt-out/)).
  The pattern across the other states, with each state's own statute as the
  authority:

  | State | Applies to | Honour an opt out signal |
  |---|---|---|
  | Virginia ([59.1-576](https://law.lis.virginia.gov/vacode/title59.1/chapter53/section59.1-576/)) | 100,000 consumers, or 25,000 and over half of revenue from sale | Not required |
  | Connecticut | From 1 July 2026: 35,000 consumers, **or any sensitive data, or offering data for sale** (P.A. 25-113) | Yes, since 1 January 2025 |
  | Texas ([HB 4, ch. 541](https://capitol.texas.gov/tlodocs/88R/billtext/html/HB00004F.htm)) | Anyone not a US small business (541.002(a)(3)) | Yes, since 1 January 2025 (541.055(e)) |
  | Oregon ([ORS 646A.572](https://oregon.public.law/statutes/ors_646A.572), unofficial host) | 100,000, or 25,000 and a quarter of revenue from sale | Yes, since 1 January 2026 |
  | Montana ([MCA 30-14-28](https://archive.legmt.gov/bills/mca/title_0300/chapter_0140/part_0280/sections_index.html)) | 25,000, or 15,000 and a quarter of revenue from sale | Yes, since 1 January 2025 |
  | Delaware ([6 Del. C. ch. 12D](https://delcode.delaware.gov/title6/c012d/index.html)) | 35,000; from 2027, 10,000 | Yes, since 1 January 2026 |
  | Minnesota, New Jersey, New Hampshire | 100,000 (MN, NJ) or 35,000 (NH), or fewer with revenue from sale | Yes |
  | Maryland ([14-4702](https://mgaleg.maryland.gov/mgawebsite/Laws/StatuteText?article=gcl&section=14-4702&enactments=false)) | 35,000, or 10,000 and a fifth of revenue from sale | Listed as a method; unsettled whether mandatory |
  | Utah, Iowa, Tennessee, Indiana, Kentucky, Rhode Island, Oklahoma (2027), Louisiana (2027), Alabama (2027), Vermont (2028) | Varied, mostly 100,000 or revenue tests | Not required in most; Louisiana as Texas; Vermont from 2028 |

  Their opt out rights are about selling data, targeted advertising and
  profiling, so a site that does none of them has nothing to opt out of. But a
  controller above a threshold also owes access, correction, deletion and
  portability on request, a privacy notice saying how to ask, and opt in for
  sensitive data
  ([Va. Code 59.1-577(A)](https://law.lis.virginia.gov/vacode/title59.1/chapter53/section59.1-577/),
  [59.1-578](https://law.lis.virginia.gov/vacode/title59.1/chapter53/section59.1-578/));
  Trovato's export, account editing and deletion already answer those
  requests. A hosted network counts consumers across all its sites, so it can
  cross a threshold that no single site would, and Texas has no volume
  threshold at all.
- **Children.** COPPA applies to a site "directed to children" under 13 or with
  actual knowledge it collects from one
  ([15 U.S.C. 6502(a)(1)](https://www.law.cornell.edu/uscode/text/15/6502)).
  A cookie identifier or IP address is personal information under the rule,
  but collecting only a persistent identifier "for the sole purpose of
  providing support for the internal operations" (authentication, security,
  site function) needs no parental consent
  ([16 CFR 312.2, 312.5(c)(7)](https://www.ecfr.gov/current/title-16/chapter-I/subchapter-C/part-312),
  as amended in 2025 with compliance from 22 April 2026). Trovato's session
  cookie fits that exception; third party tracking on a children's site does
  not.
- **Wiretap and pen register suits.** Third party scripts that capture what a
  visitor types or does have been sued under California's wiretap statute,
  which needs the consent of all parties
  ([Cal. Penal Code 631(a)](https://leginfo.legislature.ca.gov/faces/codes_displaySection.xhtml?lawCode=PEN&sectionNum=631);
  [Javier v. Assurance IQ, 9th Cir. 2022](https://cdn.ca9.uscourts.gov/datastore/memoranda/2022/05/31/21-16351.pdf)),
  and its pen register statute
  ([638.51](https://leginfo.legislature.ca.gov/faces/codes_displaySection.xhtml?lawCode=PEN&sectionNum=638.51);
  [Greenley v. Kochava, S.D. Cal. 2023](https://storage.courtlistener.com/recap/gov.uscourts.casd.741822/gov.uscourts.casd.741822.27.0.pdf)),
  and video pixels under the federal Video Privacy Protection Act
  ([18 U.S.C. 2710](https://www.law.cornell.edu/uscode/text/18/2710);
  [Salazar v. NBA, 2d Cir. 2024](https://www.supremecourt.gov/DocketPDF/24/24-994/352136/20250314113247823_National%20Basketball%20Assn%20v.%20Salazar%20-%20Cert%20Petition%20Appendix%20FILE.pdf)).
  California's SB 690 (2026) leaves pen register claims over websites to the
  Attorney General but does not touch wiretap claims
  ([SB 690](https://leginfo.legislature.ca.gov/faces/billTextClient.xhtml?bill_id=202520260SB690)).
  Pennsylvania and Florida also require all party consent to intercept
  ([18 Pa.C.S. 5704(4)](https://www.palegis.us/statutes/consolidated/view-statute?txtType=HTM&ttl=18&div=0&chapter=57&section=4&subsctn=0);
  [Fla. Stat. 934.03(2)(d)](https://www.flsenate.gov/Laws/Statutes/2025/934.03)),
  while Massachusetts' highest court held its wiretap act does not reach web
  browsing (Vita v. New England Baptist Hospital, SJC-13542, 2024).
  None of this touches a site with no third party scripts; it is one more
  reason the default stays at none, and gated scripts load only after consent.

**What this means for a Trovato site.** A small site that sells nothing, shares
nothing for advertising and runs no third party tracking is below every CCPA
threshold and has nothing to opt out of; it owes a posted privacy policy. A
site that adds advertising or tracking scripts may cross into "sharing", and
then honouring GPC is required in California and the states that list it. The
EU default (nothing optional before consent, and GPC read as a refusal) already
satisfies every US opt out rule, because a script that never loads shares
nothing.

### 3.6 The rest of the world

A network operated from Italy is under the GDPR for everything it does,
through its establishment in the Union, wherever its visitors are (GDPR
Art. 3(1)). Every regime below reaches a foreign website in some cases; most only when the
site aims at people there (offering services to them, or monitoring them),
not merely because they can open it. The EU draws the same line: "mere
accessibility" of a website is not enough to be "offering" to people in the
Union (GDPR Recital 23;
[EDPB Guidelines 3/2018 on territorial scope v2.1](https://www.edpb.europa.eu/sites/default/files/files/file1/edpb_guidelines_3_2018_territorial_scope_after_public_consultation_en_1.pdf),
pp. 17 and 18), though tracking people in the Union with cookies is
"monitoring" (p. 20). English texts for Switzerland, Japan, Korea and China are
official translations without legal force.

| Jurisdiction | Device storage rule | Basis for an account | Notice | Children | Threshold |
|---|---|---|---|---|---|
| **Canada** | No separate rule. Consent applies; opt out is acceptable for non sensitive behavioural advertising if easy, immediate and persistent ([OPC guidelines on online behavioural advertising](https://www.priv.gc.ca/en/privacy-topics/technology/online-privacy-tracking-cookies/tracking-and-ads/gl_ba_1112/)). Reaches a foreign site with a "real and substantial connection" ([A.T. v. Globe24h.com, 2017 FC 114](https://decision.tcc-cci.gc.ca/fc-cf/decisions/en/218338/1/document.do), para 48) | Consent, which may be implied; no consent beyond what the service needs as a condition of it ([PIPEDA](https://laws-lois.justice.gc.ca/eng/acts/P-8.6/FullText.html), Sch. 1 cl. 4.3.3) | Sch. 1 cl. 4.8.2; [OPC meaningful consent guidelines](https://www.priv.gc.ca/en/privacy-topics/collecting-personal-information/consent/gl_omc_201805/) | Under 13: a parent consents; avoid tracking children (OPC) | None |
| **Quebec** | Functions that identify, locate or profile a person must be disclosed and are off until the person turns them on ([S.Q. 2021, c. 25](https://www.publicationsduquebec.gouv.qc.ca/fileadmin/Fichiers_client/lois_et_reglements/LoisAnnuelles/en/2021/2021C25A.PDF), s. 8.1, read with s. 9.1) | A service the person asked for needs no further consent (s. 12) | A confidentiality policy published on the site (s. 8.2) | Under 14: a parent consents (s. 4.1) | None |
| **Brazil** | No statute; the regulator's guide puts strictly necessary cookies on legitimate interest and advertising cookies on consent, with reject all on the first layer and nothing on by default ([ANPD cookie guide, 2022](https://www.gov.br/anpd/pt-br/centrais-de-conteudo/materiais-educativos-e-publicacoes/guia-orientativo-cookies-e-protecao-de-dados-pessoais.pdf/display-file/file)). Reaches services offered to people in Brazil ([LGPD](https://www.planalto.gov.br/ccivil_03/_ato2015-2018/2018/lei/l13709.htm), art. 3) | Contract (art. 7(V)); legitimate interest (art. 7(IX)) | Art. 9 | Under 12: a parent's consent (art. 14); **no profiled advertising to anyone under 18** ([Law 15.211/2025](https://www.planalto.gov.br/ccivil_03/_ato2023-2026/2025/lei/L15211.htm), art. 22, in force March 2026) | None |
| **Switzerland** | Inform and let the user refuse: opt out, not opt in ([Telecommunications Act art. 45c](https://www.fedlex.admin.ch/eli/cc/1997/2187_2187_2187/en)); express consent for high risk cross site profiling, and after an opt in a visible reminder that it can be withdrawn ([FDPIC cookie guidelines v1.1, 2025](https://www.edoeb.admin.ch/dam/en/sd-web/brLL9rM3ny9d/Leitfaden%20des%20ED%C3%96B%20betreffend%20Datenbearbeitungen%20mittels%20Cookies%20und%20%C3%A4hnlichen%20Technologien%20V.%201.1%20vom%2006.10.2025_EN.pdf), ss. 3.10.5, 3.11) | No basis needed unless personality rights are breached; contract is a justification ([revised FADP](https://www.fedlex.admin.ch/eli/cc/2022/491/en), arts. 30, 31(2)(a)) | Art. 19 | No fixed age | None |
| **Japan** | Before a script makes the browser send data to a third party, notify or publish what is sent, to whom and why, in Japanese, unless strictly necessary, consented or opted out ([Telecommunications Business Act art. 27-12](https://laws.e-gov.go.jp/law/359AC0000000086); [MIC guidance](https://www.soumu.go.jp/main_sosiki/joho_tsusin/d_syohi/gaibusoushin_kiritsu.html), which leaves personal blogs out of scope); passing cookie ids to a recipient who links them to a person needs that person's consent ([APPI](https://www.japaneselawtranslation.go.jp/en/laws/download/4241/14/h15Aa000570305je14.0_r3A37.pdf), art. 31) | No basis needed; state and keep to the purpose (arts. 17, 18, 21) | Arts. 21, 32 | No statutory age | None |
| **South Korea** | No separate rule; the privacy policy must cover automatic collection tools and how to refuse them ([PIPA](https://www.law.go.kr/LSW/eng/engLsInfoR.do?lsiSeq=283839), art. 30(1)7); behavioural advertising guidance is unsettled | Contract (art. 15(1)4, since 2023) | Arts. 15(2), 30 | Under 14: a legal representative consents (art. 22-2) | None |
| **China** | No separate rule; no legitimate interest basis, so analytics and advertising need consent ([PIPL](http://en.npc.gov.cn.cdurl.cn/2021-12/29/c_694559.htm), arts. 13, 14). Reaches services provided to people in China (art. 3) | Contract (art. 13(2)) | Art. 17 | Under 14: a parent consents (art. 31) | None |
| **India** | No separate rule; consent or a listed "legitimate use" are the only bases ([DPDP Act 2023](https://www.meity.gov.in/static/uploads/2024/06/2bf1f0e9f04e6fb4f8fef35e82c42aa5.pdf), s. 4); main duties start around May 2027 under the 2025 Rules | Data the person "voluntarily provided" for a specified purpose (s. 7(a)) | s. 5, itemised | Under 18: a parent's verifiable consent, and **no tracking, behavioural monitoring or targeted advertising directed at children** (s. 9) | None so far |
| **Australia** | No separate rule; direct marketing opt out (APP 7) | No basis model; collect what is reasonably necessary (APP 3) | A clear, current privacy policy (APP 1.3, 1.4) and a notice at or before collection (APP 5) ([Privacy Act 1988](https://www.legislation.gov.au/C2004A03712/2026-06-04/2026-06-04/text/original/pdf)) | A children's online privacy code is being made (s. 26GC) | Businesses with A$3,000,000 turnover or less are mostly exempt (s. 6D) |
| **South Africa** | No separate rule | Contract (s. 11(1)(b)) | s. 18 ([POPIA](https://www.justice.gov.za/legislation/acts/2013-004.pdf)) | Under 18: a competent person consents (s. 35) | None |
| **Turkey** | Explicit consent for non necessary cookies under the regulator's advisory guide ([KVKK cookie guide](https://www.kvkk.gov.tr/Icerik/7353/Cerez-Uygulamalari-Hakkinda-Rehber)) | Contract | Yes | | None |

Singapore, Saudi Arabia, the UAE, Israel and Vietnam have general privacy laws
with notice and consent duties but no cookie specific rule that changes
anything below.

### 3.7 One default for everyone, and where it needs more

No rule found anywhere requires something the EU default forbids. The EU
default (nothing optional before an opt in, reject as easy as accept, a notice
linked from every page, contract for accounts) satisfies the opt out regimes
(Switzerland, Japan, Canada federally, Australia, the US) because a script
that never loads needs no opt out. What the default does not cover by itself:

| Extra | Where | How Trovato handles it |
|---|---|---|
| No targeted advertising or tracking of minors, even with consent | India s. 9(3); Brazil Law 15.211/2025 art. 22; US COPPA for under 13 | Trovato ships no advertising or tracking. The site builder page (P3) says a site likely used by minors must not add marketing scripts. No age gate in the kernel |
| The notice and banner in the visitors' language | Japan (TBA notice in Japanese); Quebec and others in practice | Banner texts are per site and translatable (P7); the notice is the site's text |
| A visible reminder after an opt in that it can be withdrawn | Switzerland (FDPIC s. 3.10.5) | The "Privacy choices" link in every page footer (P7) |
| Separate consent for transfers abroad | China art. 39; Korea art. 28-8 | Applies only to a site aimed at those countries; such a site needs advice beyond this page |
| Keep processing logs at least one year | India Rule 8(3), from 2027 | Retention windows are operator settings (B385b); a site aimed at India sets them |
| No legitimate interest basis | China, India | Only matters for optional processing, which Trovato already puts behind consent |


## 4. Requirements

### 4.1 The table

One row per obligation. "Today" is `main` at `ddfc48d3`. P3, P6, P7 and P8
each stand for a pair of prompts (P3a and P3b, and so on). Section 9 names the
prompt that closes each gap.

| # | Obligation, in one line | Where and source | When it applies | Today | Gap and plan item |
|---|---|---|---|---|---|
| R1 | Nothing non essential is stored on or read from the device before consent | EU: ePD Art. 5(3), 2/2023; IT: art. 122; UK: PECR reg. 6; BR: ANPD guide; Quebec: s. 8.1; TR: KVKK guide; opt out only in CH (TCA art. 45c), JP (TBA art. 27-12), CA (OPC), US | Any cookie, storage key, pixel or third party script not strictly necessary | Met: only the session cookie | Keep it met as features arrive (P6, P7, the amended B305b and B317) |
| R2 | Strictly necessary storage needs no consent and no banner, but is described in the notice | Exemption: ePD Art. 5(3) second sentence; WP194 s. 5; UK Sched. A1 para 4. Notice: GDPR Art. 13 (the session cookie carries personal data); Garante s. 7.1 ("on the home page or else in the general information notice") | The session cookie, CSRF, login, security, load balancing, the consent choice itself, language | Met for consent; the notice text is the site's | P3 links the notice; section 2.1 is the table a notice can copy |
| R3 | The session cookie is set only when strictly necessary, for no longer than needed | WP194 s. 3.1 (input cookies "expire when the session ends at the latest") and s. 5 ("for the duration of a session or persistent cookies limited to a few hours in some cases") | Anonymous visitors | **Partly.** Set on every plugin route GET, form or not; anonymous lifetime 24 hours while a CSRF token lives 1 hour | P2 |
| R4 | No request that sends visitors' data to a third party without a basis | GDPR Art. 6, Art. 5(1)(c), Art. 25; 2/2023 paras 33, 34; Fashion ID; [LG München I, 3 O 17493/20, 20 January 2022](https://www.gesetze-bayern.de/Content/Document/Y-300-Z-BECKRS-B-2022-N-612) (Google Fonts loaded from Google without consent: no legitimate interest, since the fonts can be served locally; damages awarded) | Fonts, CDNs, embeds on public pages | **Not met:** Google Fonts on every stock page | P1 |
| R5 | Third party embeds load only after the visitor asks (click to load), naming the provider | Fashion ID rulings 2 and 4; 2/2023 paras 33, 34, 51; 05/2020 para 44 | YouTube, Vimeo and every embed; maps; social posts | Not met in code, but every embed is blocked by the CSP today, so nothing loads | Amended B305b |
| R6 | Where consent is used: prior, informed, granular, no pre ticked boxes, no scrolling, no wall, reject on the first layer as easy as accept, X means no | GDPR Art. 4(11), 7, Recitals 32, 42, 43; Planet49; 05/2020 paras 39 to 44, 79, 86; taskforce paras 7 to 18; Garante s. 6.1, 7.1; CNIL rec. para 31, 32; ICO | Only on a site that adds a gated script or category | No banner exists; none is needed yet | P6, P7 |
| R7 | Withdrawal as easy as giving, at any time, from every page, and the visitor is told before consenting that they can withdraw | GDPR Art. 7(3); 05/2020 para 114; taskforce para 32; Garante s. 7.1 | Same | n/a | P7 ("Privacy choices" link) |
| R8 | A recorded choice is not asked again for six months unless the processing changes | Garante s. 6.2; 05/2020 para 110, 111 | Same | n/a | P7 (six month choice, re-asked on a configuration version change) |
| R9 | Consent can be demonstrated, with no more data than needed | GDPR Art. 7(1); 05/2020 paras 106 to 108; Garante s. 7.1 | Same | n/a | P6 (versioned configuration), P7 (choice and version in the browser), P8 (member's choice server side) |
| R10 | A privacy notice with the Art. 13 contents, concise and easily accessible, linked from every page | GDPR Art. 12(1), 13, 14; WP260 paras 11, 35, 36; Garante s. 7.1, 8.1, 8.2; US: CalOPPA 22575; Quebec s. 8.2; BR art. 9; CH art. 19; JP arts. 21, 32; KR art. 30; CN art. 17; IN s. 5; AU APP 1, 5; ZA s. 18 | Every site that processes personal data: every Trovato site with accounts, a contact form or server logs | **Met by the kernel (B479p3a):** each site sets its own notice and every page links it; the contact form's line and the guidance on contents are open | P3a (done), P3b |
| R11 | The notice is given at the time data is collected | GDPR Art. 13(1); WP260 para 36 | Registration, contact, comment and external login forms | Met on registration, which external login fills in, and the comment forms; not on the contact form | P3a (done), P3b (contact form) |
| R12 | Cookie information includes each cookie's duration and whether third parties can read it | Planet49 ruling 3 | Every site | A site can link a notice; what it must say is not documented yet | P3b points the notice at section 2.1; P7 shows it in the choices panel |
| R13 | The account rests on contract; consent, where used, is never bundled with it | GDPR Art. 6(1)(b), 7(4), Recital 43; 05/2020 paras 26, 31, 121 to 123; 2/2019 paras 19, 20, 25; Meta C-252/21 para 98 | Registration | Met: no consent box exists | Drop B385a's required checkbox (section 8) |
| R14 | Members can see and change their own choices on each site, and the choice follows the account | GDPR Art. 7(1), 7(3); the per tenant ruling (section 6) | Signed in members on a site with a banner | n/a | P8 |
| R15 | Export and erasure include consent records, per site | GDPR Art. 15, 17, 20 | Members | Export and deletion exist; no consent data yet | P8 extends B382b's object and the erasure registry |
| R16 | Opt out preference signals are honoured as a refusal | US: 11 CCR 7025, C.R.S. 6-1-1306; EU: GDPR Art. 21(5) (unsettled) | Sites that sell or share (US); any optional category (EU default) | n/a | P7 |
| R17 | Visitors can object to search statistics simply | UK Sched. A1 para 5(e); WP194 s. 4.3; GDPR Art. 21(1); ePD Art. 5(3) where not exempt | Every site with search statistics on | Not met: the only switch is the site setting | P5 (an objection switch on the search page) |
| R18 | Human checks process no more than needed and are named in the notice | GDPR Art. 6(1)(f), Recitals 47, 49; Art. 13(1)(e) | Forms that use a human check | n/a (no widget loads) | Amended B317a, B317b; unsettled, see 5.2 |
| R19 | A hosting operator acting for each site has an Art. 28 contract with it, lists its sub-processors and helps with requests and breaches | GDPR Art. 28, 33(2); 07/2020 para 40, 81 | A hosted network | Not written | Operator terms (section 7); no code |
| R20 | Controller and processor roles are written down; joint controllers publish the essence of their arrangement | GDPR Art. 26, 28; 07/2020 paras 54, 56 | A hosted network | Not written | Section 7 gives the split; no code |
| R21 | Records of processing are kept | GDPR Art. 30 | Every site and the operator | Not written | Section 7 gives the starting rows; no code |
| R22 | Retention periods are stated and kept | GDPR Art. 5(1)(e), 13(2)(a) | Every site | Partly: cron prunes logs, mail, analytics, exports (section 7) | B385b (in flight) |
| R23 | Data protection by design and default | GDPR Art. 25 | Every feature | Largely met: one cookie, no third parties but fonts, `CLIENT_IP_STORAGE`, no IP on comments | P1, P2 |
| R24 | No tracking or profiled advertising aimed at minors; parental consent for children's data where consent is the basis | GDPR Art. 8; IT art. 2-quinquies; UK DPA 2018 s. 123 (children's code); US COPPA; IN s. 9; BR Law 15.211 art. 22; DSA Art. 28 | Sites likely used by children | Met by default: Trovato ships no tracking or ads | P3's site builder page says a site likely used by minors must not add marketing or tracking scripts |
| R26 | Requests from people about their data are answered within a month: access, rectification, erasure, restriction, portability, objection; the right to object to legitimate interest processing is stated separately in the notice | GDPR Arts. 12(2) to (4), 15 to 18, 20, 21(1), 21(4); US state laws above their thresholds (Va. Code 59.1-577) | Every site | Largely met in code: data export (Art. 15, 20), account editing (Art. 16), account deletion (Art. 17). Restriction and objection to logs are handled by the controller by hand | P3b's site builder page says who answers and how; no code: the controller decides each request |
| R27 | Transfers outside the EEA have a safeguard and are named in the notice | GDPR Arts. 13(1)(f), 28(3)(a), 44 to 46; Decision (EU) 2023/1795 | Any outside provider (AI, mail, CDN, human check) | Operator's choice of providers | Section 7 item 2; no code |
| R28 | Marketing email needs prior consent, or for existing customers an easy opt out at collection and in every message, and never hides the sender | [ePD Art. 13(1), (2), (4)](https://eur-lex.europa.eu/legal-content/EN/TXT/?uri=CELEX:02002L0058-20091219); [UK PECR reg. 22](https://www.legislation.gov.uk/uksi/2003/2426/regulation/22); [US CAN-SPAM, 15 U.S.C. 7704](https://www.law.cornell.edu/uscode/text/15/7704) | Any plugin that sends marketing mail | Met for the opt out: every plugin mail to a user carries a per plugin unsubscribe (`user_mail_preference`, `ERR_MAIL_OPTED_OUT`). Trovato ships no marketing mail, so no consent prompt | None until a newsletter feature exists; it must ask opt in separately from registration |
| R25 | A hosting network has points of contact, moderation terms, notice and action and statements of reasons | DSA Arts. 11, 12, 14, 16, 17 | A hosted network | Not privacy law; outside this plan | Section 7 item 9 names it; a separate design |

### 4.2 What a Trovato site must do, by jurisdiction

With the defaults the plan builds, a site does the same things everywhere; this
is what each jurisdiction checks.

| Jurisdiction | The handful of things |
|---|---|
| EU and EEA (Italy, France) | Notice linked from every page and at each form (Art. 13); nothing optional before opt in; a banner that meets section 3.1 only if the site adds a gated script or auto loading embed; contract for accounts; Art. 30 records; processor terms on a network |
| United Kingdom | As the EU (the search statistics objection switch, P5, is on every site); a children's code for sites likely used by children |
| Switzerland | Notice (FADP art. 19); a way to refuse (met by the opt in); a visible "Privacy choices" link after an opt in (P7) |
| United States | A posted privacy policy saying how Do Not Track is handled (CalOPPA); honour GPC as a refusal (P7); nothing to sell or share by default, so no "Do Not Sell" link; no third party scripts before consent (wiretap risk); nothing aimed at children under 13 without COPPA work |
| Canada and Quebec | A published confidentiality policy (Quebec s. 8.2); identifying or profiling functions off until turned on (met by the opt in) |
| Brazil | Notice (art. 9); reject all and nothing on by default (met); no profiled ads to anyone under 18 |
| Japan | If the site adds scripts sending data to third parties: say in Japanese what is sent, to whom and why (TBA art. 27-12); the per site banner texts carry it |
| South Korea, China | A privacy policy covering automatic collection and how to refuse it; consent for optional processing (met); further consents only for a site aimed at those countries |
| India (from 2027) | An itemised notice; consent for optional processing (met); no tracking or targeted ads for under 18s; operator sets log retention to a year for a site aimed at India |
| Australia, South Africa | A privacy policy and a notice at collection; Australia exempts small businesses under A$3,000,000 turnover |

**Conflicts.** None found where one jurisdiction requires what another forbids.
The only per site settings the differences need are ones the plan already
has: banner texts (language) per site, and search statistics on or off for the
network with a visitor objection (P5). Everything
else is the same default everywhere.

## 5. Not required, and why

These are common practices the sources above do not ask for, or advise
against. Leaving them out is part of being compliant: each one either adds
noise that trains visitors to click through, or misstates the lawful basis.

### 5.1 The list

| Common practice | Why Trovato does not do it | Source |
|---|---|---|
| A cookie banner on a site that sets only the session cookie | Strictly necessary storage is exempt from consent; the Garante says a site with only technical cookies needs no banner, only a mention in the notice | ePD Art. 5(3) second sentence; WP194 s. 5; Garante s. 7.1; PECR Sched. A1 para 4 |
| An "I agree to the privacy policy" checkbox at registration | The account rests on contract; a consent box tells members the basis is consent, which is unfair and cannot be swapped later; a notice is read, not agreed to | 05/2020 paras 26, 31, 121 to 123; 2/2019 para 20 |
| A required consent box on the contact form | Answering a message the visitor sent is a step "at the request of the data subject" or a legitimate interest; the notice link beside the form is what Art. 13 asks | GDPR Art. 6(1)(b), (f), 13(1) |
| Asking existing members to "re-consent" when the notice changes | Nothing was consented to; changed purposes are notified, and new optional purposes are asked separately | GDPR Art. 13(3); 05/2020 paras 121 to 123; [WP29 transparency guidelines, WP260 rev.01](https://ec.europa.eu/newsroom/article29/redirection/document/51025) paras 29 to 31 (inform actively, by a message devoted to the change) |
| Asking again on every visit, or on every page | A recorded choice stands for at least six months unless the processing changes | Garante s. 6.2 |
| Logging every anonymous visitor's click on the server, with IP | Proof should take no more data than needed; the choice kept in the visitor's own browser plus the versioned banner configuration is the EDPB's own example | 05/2020 paras 106 to 108; Garante s. 7.1 |
| Consent for storing the consent choice in the browser | Recording the choice is a technical use | Garante s. 7.1; taskforce para 30 |
| Consent for the language choice or other interface preferences | Exempt user interface customisation | WP194 s. 5; PECR Sched. A1 para 6 |
| A third party consent manager (CMP) | No law requires one; a built in banner meeting R6 to R9 is compliant. Ad networks may require a certified CMP by contract; that is their policy, not the law | Google's own terms require a certified CMP only for personalised ads in the EEA, UK and Switzerland ([Google AdSense help, a contract, not law](https://support.google.com/adsense/answer/13554116?hl=en)) |
| Switching to `youtube-nocookie.com` and calling it done | The frame still makes the browser call Google; Fashion ID and 2/2023 look at the call, not the domain name | Fashion ID; 2/2023 paras 33, 34 |
| A "Do Not Sell or Share" link on every site | Only a CCPA business that sells or shares owes it; a site with no tracking has nothing to sell | Cal. Civ. Code 1798.135, 1798.140(d) |
| A Data Protection Officer for every site | Needed only where core activities are large scale regular monitoring or special categories | GDPR Art. 37(1) |
| A network level consent banner on a hosted network | Each site sets its own storage under its own host; the main site sets only the session cookie | Section 6 |
| Consent for search statistics in Italy and France | No visitor identifier, daily aggregates for one site: technical under the Garante's conditions and exempt under the CNIL's. Elsewhere in the EU see 5.2; everywhere the visitor can object (P5) and the notice mentions them, since a query can name someone | Garante s. 7.2; CNIL 2020-091 art. 5 |
| Blocking the page until the visitor chooses (a cookie wall) | Not merely unnecessary: it makes consent invalid | 05/2020 paras 39 to 41 |
| Pre ticked categories, or "legitimate interest" toggles for cookies | Not merely unnecessary: each makes consent invalid | Planet49 ruling 1; taskforce paras 10, 24 |
| An Accept button more prominent than Reject | Judged case by case at EU level (taskforce paras 17, 18), but Italy and France want the same size, emphasis and format, so Trovato makes them equal | Garante s. 7.1; CNIL rec. para 32 |

### 5.2 Unsettled points and the default chosen

| Point | Why it is unsettled | Default |
|---|---|---|
| A human check widget (Turnstile) on a form | Security processing is a legitimate interest (Recitals 47, 49), and user centric security cookies are exempt (WP194 s. 5), but no authority has ruled on a third party challenge widget under Art. 5(3) | Load the widget only on the forms that use it, only when the site turns it on, and name the provider in the notice. No consent gate. Prefer a provider that uses the data only for the check: Turnstile's own terms say it processes the IP address, TLS fingerprint and user agent to block bots as a processor, but also "to improve Turnstile" as a controller ([Turnstile privacy addendum, a vendor document](https://www.cloudflare.com/turnstile-privacy-policy/), sections 3 and 4), so a site's notice must name Cloudflare for that second purpose. Revisit if an authority rules on such widgets |
| Global Privacy Control in the EU | Art. 21(5) and one non final German ruling on Do Not Track | Read it as a refusal of every optional category |
| First party analytics across the EU | WP194 says not exempt; Italy and France exempt minimised analytics | Trovato ships only search statistics: no consent banner for them, but an objection switch for every visitor (P5) and a mention in the notice; any other analytics is a gated script. If an authority outside Italy and France asked for consent, the search beacon would become a gated category |
| The Swiss reminder after an opt in | FDPIC s. 3.10.5 asks for a prominent notice on each visit; whether a footer link is prominent enough is untested | The "Privacy choices" footer link on every page (P7b) |
| Reject on the first layer | A majority view of authorities, not a court ruling | Always on the first layer |
| The Digital Omnibus proposal | Still in negotiation | Ignore until adopted |

## 6. Many sites on one install

Accounts and sessions are network wide; content, settings, menus, files and
caches are per site ([hosted-tenancy.md](hosted-tenancy.md), "Inventory").
The ruling for this work: consent is per site, so one account decides
separately on each site it uses; each site has its own notice and its own
choices; and the network gets no consent layer of its own.

### 6.1 Who is controller of what

| Data | Controller | Why |
|---|---|---|
| A site's content, comments, members' activity on it, its contact messages, its gated scripts and their consent choices | The site's owner | The owner decides why the site exists and what it collects |
| The network account: name, email, password hash, passkeys, sessions, security log, network signup | The network operator | The network operator's own accounts (administrators) belong to the network; a site's accounts belong to that site, which its owner decides the purposes of |
| The same site data, as stored and served | The operator as the owner's **processor** | The operator hosts it on the owner's behalf and for no purpose of its own (07/2020 para 40, the hosting example) |

If the operator ever used site data for a purpose of its own (network wide
analytics, advertising, training), it would become a controller for that
(Art. 28(10)) and would need its own basis, and for any device storage its own
consent on every site. That is exactly the case the ruling rules out.

### 6.2 Where each setting lives

| Setting | Scope | Store |
|---|---|---|
| Privacy notice location (a path on the site or an absolute URL) and its version label | Per site | `site_config`, keyed `(tenant_id, key)`, as `privacy_notice` and `privacy_notice_version`, never inherited. The owner sets them on the site's settings page with `administer site settings` (`crates/kernel/src/services/site_settings.rs`). `privacy_notice_changed` holds the time the label last changed, which the kernel writes |
| Gated scripts (name, `https` source, category) | Per site | A table with `tenant_id`. Config export is network wide today (`trovato config export` has no site argument), so per site export is not built here |
| Which consent categories are offered | Derived per site: a category appears only when the site has a gated script in it, or embeds for "external media" | Computed, not stored |
| Banner texts | Per site, translatable, with kernel defaults | `site_config` |
| Banner configuration version | Per site: every change is recorded; only a change to scripts, providers or categories asks visitors again (Garante s. 6.2) | The configuration history table (P6) |
| Search statistics on or off | Network, as today: the search settings are the network's (`SearchSettings::load` reads the default tenant; [hosted-tenancy.md](hosted-tenancy.md), part 6) | Unchanged; the visitor's objection (P5) works on any site |
| The main site's notice and its label | The main site only, as any site's | The same two keys of the default tenant, set on the network's Site settings. No other site shows them |
| Consent provider | Network only, and only the built in banner for now | Section 8.1 explains why the slot waits |
| Cookie flags (`COOKIE_SECURE`, `COOKIE_SAME_SITE`), `CLIENT_IP_STORAGE`, retention windows | Network only | Environment, unchanged |

### 6.3 How a choice is scoped

- **A visitor:** per site and per browser. The choice is kept in the
  browser's `localStorage`, which belongs to the site's own origin, so no other
  site can read it, two sites on two subdomains of the base domain never share
  it, and it is never sent to the server. Recording the choice is a technical
  use that needs no consent (Garante s. 7.1), and storage that stays on the
  device is outside Art. 5(3) (2/2023 para 44).
- **A signed in member:** per site and per account. The browser's stored choice
  still drives the page, and the choice is also saved against `(account, site)` so
  it follows the member to another device on that site and can be shown,
  exported and erased (P8).
- **Pages stay cacheable.** The HTML of a public page is the same for every
  visitor whatever they chose: gated scripts are written inert and the
  built in script activates the accepted ones in the browser. The choice is
  not a cookie on purpose: the edge cache adds `Vary: Cookie` to responses
  (`crates/kernel/src/middleware/edge_cache.rs`), so a cookie holding a date
  would split a shared cache per visitor; `localStorage` never reaches the
  server and leaves the cache alone.

### 6.4 What a member who uses three sites sees

Say site A has no gated scripts, site B has an analytics script, site C embeds
videos and has a marketing script.

- On A: no banner and no choices panel, ever. A footer link to A's notice,
  which lists what A stores; on A's search page, the "Don't count my searches"
  switch (P5).
- On B: a banner the first time, with Accept all, Reject all, Choose, and an X
  that means reject. The choice is saved for six months on this browser and
  against the account for B.
- On C: its own banner, unaffected by what the member chose on B. Videos show
  a placeholder until clicked, unless the member accepted "external media" in
  C's banner.
- On another device: B and C remember the member's choice once they sign in;
  A still shows nothing.
- The account page on any site shows that site's choice; on the main site
  it lists every site's choice. The data export does the same (P8). Deleting
  the account removes every site's record with it (the erasure registry).

### 6.5 Does "no network consent layer" hold?

Yes, under three conditions, each of which follows from the sources above:

1. **The main site stores nothing optional.** Signup, sign in and network
   administration set only the session cookie, which is exempt (R2).
2. **The operator injects nothing into sites.** No network analytics, ads or
   tracking on any site's pages. If the operator ever wanted that, it would be
   a controller for it and would need consent on every site that carries it,
   which a per site banner could only collect by naming the operator as a
   separate recipient (Fashion ID, Art. 26). The default rule is simply: do
   not.
3. **Infrastructure cookies are listed.** A CDN or proxy in front of every
   site may set its own security cookies. Those can be strictly necessary
   security cookies (WP194 s. 5), but they are the operator's choice, so the
   operator lists them in a network cookie table that every site's notice
   links, and that the choices panel shows on sites that have one (P3, P7).

An account needs a **notice**, not a consent layer, and only one: an account
belongs to one site, whose owner is its controller, so a person signing up on a
site sees that site's notice (Art. 13(1)). The operator is the controller of the
accounts on the main site, which the main site's own notice covers. Nothing of
the network's is shown on another site (P3a).

## 7. What the network operator owes instead of a consent layer

None of this is code; it is what the operator's terms and documents must say.
The one setting it needs is the main site's own privacy notice (P3a).

1. **Processor terms with every site owner** (GDPR Art. 28(3), 28(9)): the
   subject and duration, the nature and purpose, the types of data and of
   people, and the processor's duties listed in section 3.1. A standard
   take it or leave it agreement inside the terms of service is fine for a
   standardised hosting service, provided its terms still meet Art. 28(3) and leave the site owner's own instructions on retention and deletion intact (07/2020 paras 108, 109 and the cloud service provider example).
2. **A list of sub-processors** with general written authorisation and notice
   of changes (Art. 28(2), 28(4)): the hosting and storage provider, the CDN,
   the mail provider, the AI provider if the network offers one, the human
   check provider if one is turned on. For each one outside the EEA, the
   transfer safeguard (GDPR Arts. 44 to 46: an adequacy decision such as
   [2023/1795](https://eur-lex.europa.eu/eli/dec_impl/2023/1795/oj) for a
   certified US recipient, or standard contractual clauses), and transfers
   only on the site owner's documented instructions (Art. 28(3)(a)). The same
   facts go into each notice (Art. 13(1)(f)).
3. **Its own notice for the accounts on the main site** (Art. 13): the operator
   is the controller of those accounts, their sessions and passkeys, and of the
   security log. It is the main site's privacy notice, linked from every page of
   the main site and its registration form (P3a). Another site's accounts belong
   to that site, whose own notice covers them, and names the operator as its
   processor (Art. 13(1)(e); WP260 paras 11, 36).
4. **A network cookie table**: the session cookie, and any cookie the CDN or
   proxy in front of the sites sets, with purpose, lifetime and provider. For
   example Cloudflare's bot management cookie `__cf_bm`, which its own
   documentation says is per site and expires after 30 minutes of inactivity
   ([Cloudflare cookies, a vendor document](https://developers.cloudflare.com/fundamentals/reference/policies-compliances/cloudflare-cookies/)). Every site's notice links
   the table, and the choices panel shows it where a site has one (P3, P7).
5. **Records of processing** (Art. 30(1) as controller of accounts, Art. 30(2)
   as processor for the sites). Starting rows: accounts and sessions;
   security audit log (365 days, `SECURITY_AUDIT_RETENTION_DAYS`); site log
   (30 days); plugin audit log (90 days); mail bodies (7 days) and mail log
   (90 days); search statistics (90 days, no identifiers); data export
   archives (168 hours); form state (6 hours). B385b's
   `docs/deployment/data-retention.md` becomes the authoritative list.
6. **Breaches.** As processor, tell site owners without undue delay
   (Art. 33(2)). As controller of the network accounts, tell the supervisory
   authority within 72 hours (Art. 33(1)), tell the people affected when the
   risk to them is high (Art. 34), and keep a register of every breach
   (Art. 33(5)). Site owners owe the same for their own data. And security
   appropriate to the risk (Art. 32).
7. **Help with requests**: a site owner must be able to answer a member's
   access, export and erasure requests for their site (Art. 28(3)(e)). The
   tenant scoped export and the erasure registry already do this (section 9.2).
8. **The written split of roles** from section 6.1, in the terms, so members
   and site owners can see who answers for what (Art. 26(2) if any processing
   turns out to be joint).
9. **Hosting service duties** under the Digital Services Act, which are not
   privacy law but sit beside it
   ([Regulation (EU) 2022/2065](https://eur-lex.europa.eu/eli/reg/2022/2065/oj)).
   A network that stores and publishes other people's sites is a hosting
   service and probably an online platform (Art. 3(g), 3(i); a comments section
   alone would not be, Recital 13). It owes points of contact for authorities
   and users (Arts. 11, 12), terms that explain content moderation (Art. 14), a
   notice and action mechanism (Art. 16) and statements of reasons (Art. 17).
   A micro or small enterprise is exempt from the platform section (Art. 19),
   which includes the dark patterns ban (Art. 25, which does not apply to
   practices covered by the GDPR or the Unfair Commercial Practices Directive,
   Art. 25(2)), advertising transparency (Art. 26) and the ban on profiling
   based ads to minors (Art. 28). Every hosting service, small or not, must
   report a suspected criminal offence threatening life or safety (Art. 18);
   small enterprises are exempt from transparency reports (Art. 15(2)).
10. **No device storage or third party script of its own on any site** (6.5).

What the operator does **not** owe: a banner on the main site (it sets only
the session cookie), consent for the account (contract), or a DPO unless its
core activity becomes large scale monitoring (Art. 37(1)).

## 8. What happens to the two earlier prompts

### 8.1 The consent slot (B322)

| Keep | Drop | Add |
|---|---|---|
| Gated scripts as configuration, rendered inert (`type="text/plain"` with the category in a data attribute), activated in the browser only after consent | The `privacy.consent` slot and the `SLOT_PRIVACY_CONSENT` setting, for now | Gated scripts and their configuration are **per site** (`tenant_id`), and so are the CSP sources they add |
| HTML identical for every visitor, so pages stay cacheable | The Iubenda plugin | The banner appears only on a site that has a gated script or an "external media" choice; a stock site shows none |
| The strict CSP: every new source comes from validated configuration | Per category choices hidden behind a second layer | Reject all and an X that means reject on the first layer (taskforce para 8; Garante s. 7.1) |
| A small built in banner: accept all, reject all, per category, a footer link that reopens it | | A versioned configuration history, and the version stored with the choice, so a change re-asks and the site can show what was presented (05/2020 para 108) |
| The choice kept six months | A cookie for it (kept in `localStorage` instead, so the edge cache is not split per visitor) | `Sec-GPC: 1` and `navigator.globalPrivacyControl` read as reject all, shown as honoured (11 CCR 7025(c)(6)) |
| Labels translated, keyboard operable, no serious axe violations | A banner or panel on a site with nothing to choose | A "Privacy choices" panel, reached from every page's footer, on sites with gated scripts: the cookie table, the scripts and the notice link |
| | | Gated scripts never render on admin, account or sign in pages, nor for viewers with administrative permissions, and adding one needs its own permission (section 9.3, P6) |

Why the slot waits. A slot is chosen by an environment variable for the whole
install ([slots.md](slots.md), "The setting"), but on a network the banner
provider would be per site, and no cited requirement needs an outside consent
manager: the built in banner meets every condition in section 4. The one real
driver is contractual: ad networks require a certified consent manager for
personalised ads (section 5.1). When a site needs that, the slot is designed
then, with a per site provider choice, and B322's Iubenda work comes back. The
`privacy.consent` line in [slots.md](slots.md) points here.

B322 becomes four prompts, P6a to P7b, below.

### 8.2 Consent at registration (B385a)

| Keep | Drop | Add |
|---|---|---|
| A site setting for the notice location and its version, empty by default, with nothing shown when empty | The required "I agree to the privacy policy" checkbox (R13, 5.1) | The setting is **per site**, the main site's among them (P3a, done) |
| | The `user_consent_event` table and its `given`/`withdrawn` history for the account | A link to the site's own notice on the registration and comment forms (P3a, done) and the contact form (P3b) (Art. 13(1)) |
| | The re-consent interstitial when the version changes | A one time, dismissible "our privacy notice changed" message per account and site when the version changes (WP260 paras 29 to 31) (P4) |
| | "Withdraw consent" on the account page, and limiting the account after withdrawal | The member's cookie choices per site, saved against the account, shown on the account page, exported and erased (P8) |
| The export shows the consent record | Writing `users.consent_given`, `consent_date`, `consent_version` | The export's `consent` object (B382b) is fed from the per site choices (P8); the three network wide columns are never written and are dropped in a later release (expand then contract) |

`users.data_retention_days` is not consent at all; B385b already gives it a
meaning ("delete what I post after N days") and keeps it.

## 9. The plan

Twelve kernel prompts, in order, each under two hours and one merged pull
request, plus amendments to four prompts already queued. P1 to P5 make every
site compliant with no banner (P3 means P3a and P3b); P6a to P8b are needed only once a site adds a
script that needs consent, and they are what B322 and B385a become. Below, "P6"
means P6a and P6b together, and likewise for P7 and P8.

### 9.1 Order

| # | Prompt | Waits on | Closes |
|---|---|---|---|
| P1 | Fonts served by the site, Google gone from the CSP (done in BG44) | nothing | R4, R23 |
| P2 | The session cookie only where a form needs it, and only for the browser session | nothing | R3 |
| P3a | A privacy notice per site, the main site's among them, linked from every page, registration and comments (done in B479p3a) | nothing | R10, R11 (kernel forms), network item 3 |
| P3b | The contact form's notice line, and the site builder page on what a notice must contain | P3a | R11 (contact), R12, R24, R26, R27 guidance |
| P4 | "Our privacy notice changed", once per account and site | P3a | WP260 paras 29 to 31 |
| P5 | "Don't count my searches" on the search page, honoured by the beacon and by sentiment classification | nothing | R17 |
| P6a | Gated scripts per site: storage, versioned history, permission, admin page | B317a | R9 (server half) |
| P6b | Gated scripts rendered inert on public pages only, with per site CSP sources | P6a, B364 | R1 |
| P7a | The built in banner, on sites with gated scripts | P6b | R6, R8, R9 |
| P7b | The "Privacy choices" panel, withdrawal, and GPC | P7a (and the amended B305b for "external media") | R7, R12, R16 |
| P8a | A member's choices per site: saved, restored, erased | P7b | R14, R15 (erasure) |
| P8b | A member's choices per site: account page and export | P8a, B382b | R14, R15 (export) |
| later | Drop `users.consent_given`, `consent_date`, `consent_version` | one release after P8b | expand then contract |

Amended, not new: **B305b** (click to load, R5), **B317a and B317b** (human
check limits, R18). Unchanged but relied on: **B364** (jsDelivr leaves the
CSP), **B382b** (the export's `consent` object), **B384a** (merged; the
erasure registry), **B385b** (retention), **B134** (no inline styles), and the
tenancy parts (BG4 merged parts 1 to 6; BG4i site roles).

### 9.2 In flight pieces and where they are reused

| Piece | State | Reused by |
|---|---|---|
| Data export, `services/data_export.rs`, tenant scoped (B382ab, merged #474) | Merged | P8 adds the site's choices to it |
| The export's `consent` object and format doc (B382b, `docs/user-data-export.md`) | Queued | P8 changes its source to the per site choices; the key stays |
| Account deletion and the erasure registry, `services/user_erasure.rs`, guarded by `user_data_coverage_test.rs` (B384ab, merged #473) | Merged | P4 and P8 register their tables; nothing new deletes accounts |
| Retention enforcement and `docs/deployment/data-retention.md` (B385b) | Queued | Section 7's records of processing; P3's notice guidance points to it |
| Human check slot and Turnstile (B317a, B317b) | Queued | P6 reuses B317a's CSP source function and description validation; P7 lists the provider |
| oEmbed remote media (B305b) | Queued | Amended for click to load; P7's "external media" category |
| CSP without jsDelivr (B364) | Queued | Removes the editor's last third party request |
| Image metadata stripping (B380a, B380b) | Running and queued | Data minimisation for uploads (Art. 25); nothing to add |
| Tenancy: per site `site_config`, menus, tiles, plugin variables, caches (BG4c to BG4h, merged) | Merged | P3, P6, P7 store per site settings there |
| Tenancy part 7, site roles (BG4i) | Not started | Lets site owners edit P6 settings; until then network administrators do. P3a did not wait: the site's settings page writes its two keys |
| Edge caching (`middleware/edge_cache.rs`, B303, merged) | Merged | P6 and P7 keep public HTML identical so it stays cached |
| Search statistics settings and sentiment (`search/settings.rs`, `routes/api_search.rs`) | Merged | P5's objection switch |
| Mail preferences and unsubscribe (`user_mail_preference`) | Merged | Unchanged; any future marketing mail is opt in (ePD Art. 13) |

### 9.3 The prompts

**P1. Fonts served by the site.** Done in BG44: Inter and JetBrains Mono are served from `/static/fonts/`, and the CSP names no font host.
- Goal: a stock themed page makes no request to any other host.
- Extends: `static/css/theme.css` (the `@import` at the top), `templates/base.html`, `DEFAULT_CSP` in `crates/kernel/src/middleware/security_headers.rs`.
- Must not rebuild: static file serving, the theme registry, the CSP builder.
- Waits on: nothing. Rebases over B134 and B364, which also edit the CSP.
- Acceptance: `theme.css` and every stock template contain no `fonts.googleapis.com` or `fonts.gstatic.com`; the CSP header contains neither; the Inter and JetBrains Mono files (OFL, with their licence) are served from `/static/fonts/`; a browser test of an anonymous item page records zero requests to other hosts; the existing theme and CSP tests pass.

**P2. The session cookie only where a form needs it, for the browser session.**
- Goal: an anonymous visitor gets the `id` cookie only on a page that holds a form, and every `id` cookie ends when the browser closes (WP194 s. 3.1, s. 5).
- Extends: `crates/kernel/src/session.rs` (`with_expiry`), the CSRF minting in `routes/plugin_api.rs`, `form/csrf.rs`.
- Must not rebuild: CSRF tokens, the session store, the edge cache's cookie rule.
- Waits on: nothing.
- Acceptance: `Set-Cookie` for `id` has no `Max-Age` or `Expires`; a session idle past 24 hours is still refused by the server (with `Expiry::OnSessionEnd` the store keeps a session two weeks and has no idle limit, so this needs a last seen check of its own); an anonymous plugin route request whose token the response does not use leaves the session empty, so no cookie is sent; an anonymous GET of a plugin route whose response holds no token (for example `/groups`) sends no `Set-Cookie`, and `/contact` still does and still submits; the edge cache tests that count cookies are updated with the reason; `performance_test` counts updated if they move.
- Also: the login form's "Remember me" box does nothing today. If it is ever built, the box itself labelled "uses cookies" is the consent for the long lived cookie (WP194 s. 3.2); this prompt does not build it.

**P3a. A privacy notice per site.** Done in B479p3a.
- What: every page of a site that has set a privacy notice links it, and so do its registration and comment forms. A site that has set none looks as it did, and never shows another site's.
- Settings: `privacy_notice` (a path on the site or an `https` address) and `privacy_notice_version`, a label of at most 64 characters for the present text, both empty by default. When the label changes from one text to another, the kernel keeps the time in `privacy_notice_changed`, in the same statement, for P4. The first label records no time; clearing the label clears it.
- Who sets it: a site's owner on the site's own settings page or with the tool `site_settings_save`; on the network's host and on a single site, whoever may edit Site settings there.
- One notice, not two: an account belongs to one site, so there is no separate network notice. The main site's covers the accounts on the network's host.
- Shows: "Privacy notice" in the footer, drawn by `templates/base.html` outside the `footer` block so that no theme's page template can leave it out, with the address in the page context as `privacy_notice_href`; "How this site uses your data: privacy notice" above the button of the registration form, which external login fills in, and of both comment forms. No checkbox (R13).
- Reminds: one row in the network's status report, for a main site that takes registrations or messages with no notice and for the active sites that have none; and the field's description on a site's settings page.
- Not shown on: the maintenance page, which is drawn without a site's settings, and the administration pages.
- Code: `crates/kernel/src/services/privacy_notice.rs`; tests in `crates/kernel/tests/privacy_notice_test.rs`.

**P3b. The contact form's notice line, and the site builder page.**
- Goal: the contact form shows the first layer of the notice where the visitor types (WP260 para 36), and site builders have one page that says what their notice must contain.
- Shows: above the contact form, one line naming the site as the recipient and the purpose ("to answer your message"), and linking the notice for the rest, including rights.
- Extends: the plugin request context, with the site's notice location as an additive field (the contract grows only by addition); `plugins/trovato_contact`.
- Docs: a site builder page listing what the notice must contain: the Art. 13 items (section 3.1), the coding criteria of cookie names (Garante s. 8.2), the right to object stated separately (Art. 21(4)), who answers requests and within a month (Art. 12(3)), transfers and their safeguards, how Do Not Track and GPC are handled (CalOPPA 22575(b)(5)), section 2.1's cookie table and the network cookie table; and that a site likely used by minors must not add marketing or tracking scripts (R24).
- Must not rebuild: the contact form, the forms pipeline.
- Waits on: P3a.
- Acceptance: with a notice set, the contact page shows the line and the link, and without one it is unchanged; another site's contact page shows its own notice; the plugin SDK change is additive and the plugin contract tests pass.

**P4. "Our privacy notice changed", once.**
- Goal: when a site's notice label changes (`privacy_notice_version`, its time in `privacy_notice_changed`), each signed in account sees a short message with a link the next time it opens a page there, once (WP260 paras 29 to 31).
- Extends: P3's settings, the flash message rendering in `routes/flash.rs`.
- Stores: `(user_id, tenant_id, version, seen_at)`, registered in `services/user_erasure.rs` and included in the export.
- Must not rebuild: flash messages, the export builder, the registry.
- Must not: block any page, ask for agreement, or show anything on a first visit.
- Limits: this is the minimum. For a fundamental change (new recipients, new transfers) WP260 para 30 asks for notice well before the change takes effect by an effective channel; the site builder page (P3b) says to also mail members then, which the operator does with the existing mail tools.
- Waits on: P3.
- Acceptance: changing the version shows the message once per account and site, not on another site; a new account sees nothing; `user_data_coverage_test` passes with the new table; the export lists the versions seen; `performance_test` counts updated for the signed in page.

**P5. "Don't count my searches".**
- Goal: a visitor can object, on the page where search statistics are gathered, and nothing about their searches is then counted or classified (PECR Sched. A1 para 5(e); GDPR Art. 21).
- Shows: on the search page, when search statistics are on, one line saying searches are counted anonymously per day, with a "Don't count my searches" switch. The choice is kept in `localStorage` on that host (it never leaves the device, 2/2023 para 44). `Sec-GPC: 1` and `navigator.globalPrivacyControl` count as an objection.
- Effect: `scolta.js` sends no `/api/v1/search/log` beacon, and its follow up requests carry a flag that stops the kernel from submitting the exchange for sentiment classification (`routes/api_search.rs`, the `sentiment().submit` call).
- Extends: `static/js/scolta.js`, `templates/search.html`, the follow up route in `routes/api_search.rs`, the existing `search` settings.
- Must not rebuild: the analytics tables, the settings model, the sentiment queue.
- Waits on: nothing.
- Acceptance: with the switch off, a browser test records no beacon; with analytics and sentiment on, a successful follow up after objecting submits nothing for classification, and one without the objection still does; with GPC on, no beacon and no classification; with search statistics off, the line is not shown; no inline script or style.

**P6a. Gated scripts per site: storage, history and the admin page.**
- Goal: a site's administrators can list third party scripts for the site, and every change is kept as a numbered version.
- Stores: a `gated_script` table with `tenant_id` (name, `https` source, category from `analytics`, `marketing`, `preferences`, optional `async`, `defer`), and a configuration history (`tenant_id`, version, the full configuration and banner texts as JSON, created). A save that changes nothing adds no version. Each version also carries a consent revision, which only a change to scripts, providers or categories raises; text edits are recorded but do not ask visitors again (Garante s. 6.2). A version is kept while any member's choice (P8a) refers to it and for six months after a newer one replaces it, the longest a visitor's stored choice can refer to it; older ones are pruned by cron. Per site config export does not exist (`trovato config export` is network wide) and is not built here.
- Permission: `administer gated scripts`, a permission of its own, never part of a site role by default. Until site roles exist (BG4i) only network administrators hold it.
- Extends: B317a's description validation for `https` URLs; the forms pipeline for one admin page; the cron task registry.
- Must not rebuild: URL validation, the forms pipeline, config export.
- Waits on: B317a merged.
- Acceptance: a non `https` source, inline code or a disallowed attribute is refused; each change adds one history row and an unchanged save adds none; versions past the retention rule are pruned; a user without the permission cannot reach the page; tenant isolation rows for both tables.

**P6b. Gated scripts per site: rendering and the CSP.**
- Goal: the site's gated scripts are written into its public pages inert, and the site's CSP allows exactly their origins.
- Trust boundary: a gated script is outside code that runs with the site's origin, so once active it can act as any signed in viewer of that site. Gated scripts are written only into the site's public pages: never on `/admin`, `/user`, sign in, registration, password, recovery, account deletion or installer pages, and never into a page served to a viewer with any administrative permission.
- Extends: B317a's function that appends validated sources to the CSP, made per request from the resolved tenant; the page template's end of body.
- Must not rebuild: the CSP builder, the edge cache.
- Waits on: P6a, B364 merged.
- Acceptance: a configured script appears as `<script type="text/plain" data-consent-category="analytics" data-src="…">` and never executable; anonymous HTML is byte identical for every visitor; site A's CSP lists A's origins and site B's does not; no gated script tag on an admin page, an account page, the sign in page, or any page for a viewer with an administrative permission; no inline style (B134); `performance_test` counts updated.

**P7a. The built in banner.**
- Goal: on a site with gated scripts, a banner that meets R6 to R9 and activates only what the visitor accepted. A site with nothing to choose shows nothing; its notice (P3) carries the cookie information.
- Banner: Accept all, Reject all and Choose on the first layer, equal in size and contrast; an X that rejects; categories off until switched on; large enough to interrupt browsing perceptibly. Its text says what each category is for, that closing with the X keeps only what is necessary, and that the choice can be changed at any time from the footer link (GDPR Art. 7(3); Garante s. 7.1). Texts are per site settings with kernel defaults, translated.
- Choice: kept by the script in `localStorage` on the site's origin, holding the accepted categories, the configuration version and the date; treated as absent after six months; a newer consent revision asks again. Not a cookie, so the edge cache is not split (6.3).
- Extends: P6b's inert scripts; interface translation.
- Must not rebuild: the edge cache, interface translation.
- Waits on: P6b.
- Acceptance (browser tests): no banner on a site with no gated script; on one with a script, accept loads it, reject and X do not, nothing loads before a choice; a stored choice older than six months asks again; a change of scripts or categories asks again and a text edit does not; the HTML is byte identical before and after a choice; zero serious or critical axe violations; one static script file and no inline script or style.

**P7b. The "Privacy choices" panel and opt out signals.**
- Goal: on a site with gated scripts, a footer link on every page opens a panel that says what the site stores and lets the visitor change their mind; GPC is honoured.
- Panel: lists the kernel cookies (section 2.1), the network's extra cookies (one network setting for CDN cookies), the site's gated scripts by provider, purpose and category, and the notice link. Changing a choice from accepted to refused reloads the page, because a script already running cannot be stopped any other way.
- Signals: `Sec-GPC: 1` or `navigator.globalPrivacyControl` means reject all, no banner, and the panel says the signal was honoured (11 CCR 7025(c)(6)). The signal wins over a stored acceptance of the `marketing` category, including a signed in member's stored choice (7025(c)(1), (c)(3)); the visitor may still opt in to other categories from the panel, and a later visit without the signal does not count as consent (7025(c)(5)).
- Extends: P7a's script and stored choice, P3's footer.
- Must not rebuild: the banner, the settings storage.
- Waits on: P7a. The "external media" category (accepting loads embeds without a click) waits on the amended B305b; whichever lands second adds it.
- Acceptance (browser tests): the footer link appears only on sites with gated scripts; with GPC on, the script never loads and no banner shows; accepting, then withdrawing through the panel, reloads the page and the browser records no request to the script's origin after the reload or on the next page; zero serious or critical axe violations.

**P8a. A member's choices per site: saved and restored.**
- Goal: a signed in member's choice on a site is kept against the account and that site, and applies on another device and on a shared browser.
- Stores: `consent_choice` (`user_id`, `tenant_id`, categories, configuration version, decided at), appended on each decision and never updated, so an earlier grant can still be shown after a later withdrawal (GDPR Art. 7(1); 05/2020 para 107). The rows are small and few per member and go when the account goes; the newest row per site is the current choice. Registered in `services/user_erasure.rs`.
- Sign in on a shared browser: the account's stored choice for the site is authoritative, except that an opt out signal still wins over a stored `marketing` acceptance (P7b). On sign in nothing gated is activated until the script has the account's choice; if the account has none, the banner asks whatever the browser holds, and the answer replaces it.
- Extends: P7a's script (a CSRF protected same origin call when signed in), the erasure registry.
- Must not rebuild: the banner, the erasure path.
- Must not write: `users.consent_given`, `consent_date`, `consent_version`.
- Waits on: P7b.
- Acceptance: deciding on site B while signed in writes one row for B only, and a second decision adds a row without changing the first; signing in on a second browser applies B's choice and shows no banner there; site C is unaffected; member A accepts, signs out, member B with no stored choice signs in on the same browser, and no request to a gated origin happens until B decides; deleting the account removes all rows (`user_data_coverage_test`).

**P8b. A member's choices per site: shown and exported.**
- Goal: the account page shows the member's current choice on this site with a link to change it, and the data export carries the choices.
- Extends: the account page; the export's `consent` object from B382b, now fed from `consent_choice` (this site's rows on a site, every site's on the main site), with the format document updated as additive.
- Must not rebuild: the export builder or its format.
- Waits on: P8a, B382b.
- Acceptance: the account page on B shows B's choice and nothing from C; the export on B lists B's rows and on the main site every row; the `consent` object no longer reads the `users` columns.

### 9.4 Amendments to queued prompts

- **B305b (oEmbed).** Render every remote embed as a placeholder first: the
  locally stored thumbnail and title, a line naming the provider and linking
  its privacy policy, and a "Load video" button; a static script inserts the
  sandboxed iframe on click; with JavaScript off, a link to the video. Apply
  the same placeholder to the page builder YouTube component and the block
  editor's `render_embed`. Acceptance: the initial HTML holds no third party
  iframe and a browser test records no request to the provider before the
  click. Reason: Fashion ID rulings 2 and 4; 2/2023 paras 33, 34.
- **B317a and B317b (human check).** Keep the widget limited to the forms the
  operator marks and off by default; leave Turnstile's pre-clearance cookie off
  (it would set `cf_clearance`); the site's notice names the provider, and so does P7's panel where a site has one. No consent gate
  (section 5.2).
- **B322 and B385a.** Replaced by P6, P7 and P3, P4, P8 as section 8 says. Do
  not run either as written.
