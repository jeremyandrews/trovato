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
version of the banner configuration in the visitor's own cookie; keep every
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
- Analytics count as technical, and so need no consent, when they are used
  only for aggregate statistics about one site, at least the fourth part of the
  IP address is masked, and the provider does not combine or pass on the data
  (section 7.2).
- A US analytics provider without transfer safeguards was found unlawful in
  2022 ([Garante, doc. web 9782890](https://www.garanteprivacy.it/home/docweb/-/docweb-display/docweb/9782890));
  the EU to US adequacy decision of 2023 has since changed the transfer
  analysis, so this is a reason to prefer no third party analytics, not a ban.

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
Trovato's search statistics already meet these conditions: no device storage,
no identifier, daily aggregates, kept 90 days.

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

**The one difference that matters to Trovato:** under the UK statistics
exemption a site must offer a way to object to its statistics. Search
statistics need an objection switch for a site that targets the UK; the EU
conditions (Italy, France) do not ask for one.

### 3.5 United States: notice everywhere, opt out where data is sold or shared

There is no US rule like Article 5(3). What reaches a Trovato site:

- **California's privacy policy law (CalOPPA)** asks any commercial site that
  collects personally identifiable information from California residents to
  post a privacy policy conspicuously, including how it responds to Do Not
  Track signals. CALOPPA_CITE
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
  that browser or device", and from 2026 must show whether it honoured it
  ([11 CCR 7025(b), (c)(1), (c)(6)](https://cppa.ca.gov/regulations/pdf/ccpa_statute_eff_20260101.pdf)).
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
  2024 ([SB21-190, C.R.S. 6-1-1306(1)(a)(IV)(B)](https://content.leg.colorado.gov/sites/default/files/2021a_190_signed.pdf)),
  and its Attorney General recognises GPC ([coag.gov](https://coag.gov/opt-out/)).
  US_STATES_TABLE
- **Children.** COPPA_TEXT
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
  OTHER_WIRETAP
  None of this touches a site with no third party scripts; it is one more
  reason the default stays at none, and gated scripts load only after consent.

**What this means for a Trovato site.** A small blog that sells nothing, shares
nothing for advertising and runs no third party tracking is below every CCPA
threshold and has nothing to opt out of; it owes a posted privacy policy. A
site that adds advertising or tracking scripts may cross into "sharing", and
then honouring GPC is required in California and the states that list it. The
EU default (nothing optional before consent, and GPC read as a refusal) already
satisfies every US opt out rule, because a script that never loads shares
nothing.

ROW_SECTION

## 4. Requirements

One row per obligation. "Today" is `main` at `ddfc48d3`. Section 9 names the
prompt that closes each gap.

| # | Obligation, in one line | Where and source | When it applies | Today | Gap and plan item |
|---|---|---|---|---|---|
| R1 | Nothing non essential is stored on or read from the device before consent | EU: ePD Art. 5(3), 2/2023; IT: art. 122; UK: PECR reg. 6; ROW_R1 | Any cookie, storage key, pixel or third party script not strictly necessary | Met: only the session cookie | Keep it met as features arrive (P5, P6, the amended B305b and B317) |
| R2 | Strictly necessary storage needs no consent and no banner, but is described in the notice | EU: Art. 5(3) second sentence; WP194 s. 5; Garante s. 7.1; UK: Sched. A1 para 4 and ICO | The session cookie, CSRF, login, security, load balancing, the consent choice itself, language | Met for consent; the notice text is the site's | P3 links the notice; section 2.1 is the table a notice can copy |
| R3 | The session cookie is set only when strictly necessary, for no longer than needed | WP194 s. 3.1 (input cookies "expire when the session ends at the latest") and s. 5 ("for the duration of a session or persistent cookies limited to a few hours in some cases") | Anonymous visitors | **Partly.** Set on every plugin route GET, form or not; anonymous lifetime 24 hours while a CSRF token lives 1 hour | P2 |
| R4 | No request that sends visitors' data to a third party without a basis | GDPR Art. 6, Art. 5(1)(c), Art. 25; 2/2023 paras 33, 34; Fashion ID; [LG München I, 3 O 17493/20, 20 January 2022](https://www.gesetze-bayern.de/Content/Document/Y-300-Z-BECKRS-B-2022-N-612) (Google Fonts loaded from Google without consent: no legitimate interest, since the fonts can be served locally; damages awarded) | Fonts, CDNs, embeds on public pages | **Not met:** Google Fonts on every stock page | P1 |
| R5 | Third party embeds load only after the visitor asks (click to load), naming the provider | Fashion ID rulings 2 and 4; 2/2023 paras 33, 34, 51; 05/2020 para 44 | YouTube, Vimeo and every embed; maps; social posts | Not met in code, but every embed is blocked by the CSP today, so nothing loads | Amended B305b |
| R6 | Where consent is used: prior, informed, granular, no pre ticked boxes, no scrolling, no wall, reject on the first layer as easy as accept, X means no | GDPR Art. 4(11), 7, Recitals 32, 42, 43; Planet49; 05/2020 paras 39 to 44, 79, 86; taskforce paras 7 to 18; Garante s. 6.1, 7.1; CNIL rec. para 31, 32; ICO | Only on a blog that adds a gated script or category | No banner exists; none is needed yet | P5, P6 |
| R7 | Withdrawal as easy as giving, at any time, from every page | GDPR Art. 7(3); 05/2020 para 114; taskforce para 32; Garante s. 7.1 | Same | n/a | P6 ("Privacy choices" link) |
| R8 | A recorded choice is not asked again for six months unless the processing changes | Garante s. 6.2; 05/2020 para 110, 111 | Same | n/a | P6 (six month choice, re-asked on a configuration version change) |
| R9 | Consent can be demonstrated, with no more data than needed | GDPR Art. 7(1); 05/2020 paras 106 to 108; Garante s. 7.1 | Same | n/a | P5 (versioned configuration), P6 (choice and version in the cookie), P7 (member's choice server side) |
| R10 | A privacy notice with the Art. 13 contents, concise and easily accessible, linked from every page | GDPR Art. 12(1), 13, 14; WP260 paras 11, 35, 36; Garante s. 7.1, 8.1; US: CALOPPA_SHORT; ROW_R10 | Every site that processes personal data: every Trovato site with accounts, a contact form or server logs | **Not met:** no setting, no link, nothing on registration or contact forms | P3 |
| R11 | The notice is given at the time data is collected | GDPR Art. 13(1); WP260 para 36 | Registration, contact, comment and external login forms | Not met | P3 |
| R12 | Cookie information includes each cookie's duration and whether third parties can read it | Planet49 ruling 3 | Every site | Not met (no notice) | P3 points the notice at section 2.1; P6 shows it in the choices panel |
| R13 | The account rests on contract; consent, where used, is never bundled with it | GDPR Art. 6(1)(b), 7(4), Recital 43; 05/2020 paras 26, 31, 121 to 123; 2/2019 paras 19, 20, 25; Meta C-252/21 para 98 | Registration | Met: no consent box exists | Drop B385a's required checkbox (section 8) |
| R14 | Members can see and change their own choices on each blog, and the choice follows the account | GDPR Art. 7(1), 7(3); the per tenant ruling (section 6) | Signed in members on a blog with a banner | n/a | P7 |
| R15 | Export and erasure include consent records, per blog | GDPR Art. 15, 17, 20 | Members | Export and deletion exist; no consent data yet | P7 extends B382b's object and the erasure registry |
| R16 | Opt out preference signals are honoured as a refusal | US: 11 CCR 7025, C.R.S. 6-1-1306; EU: GDPR Art. 21(5) (unsettled) | Sites that sell or share (US); any optional category (EU default) | n/a | P6 |
| R17 | Statistics gathered under the UK exemption can be objected to simply | UK Sched. A1 para 5(e); ICO | UK targeted sites with search statistics on | Not met: the only switch is the site setting | P6 (an objection switch in the choices panel) |
| R18 | Human checks process no more than needed and are named in the notice | GDPR Art. 6(1)(f), Recitals 47, 49; Art. 13(1)(e) | Forms that use a human check | n/a (no widget loads) | Amended B317a, B317b; unsettled, see 5.2 |
| R19 | A hosting operator acting for each blog has an Art. 28 contract with it, lists its sub-processors and helps with requests and breaches | GDPR Art. 28, 33(2); 07/2020 para 40, 81 | A hosted network | Not written | Operator terms (section 7); no code |
| R20 | Controller and processor roles are written down; joint controllers publish the essence of their arrangement | GDPR Art. 26, 28; 07/2020 paras 54, 56 | A hosted network | Not written | Section 7 gives the split; no code |
| R21 | Records of processing are kept | GDPR Art. 30 | Every site and the operator | Not written | Section 7 gives the starting rows; no code |
| R22 | Retention periods are stated and kept | GDPR Art. 5(1)(e), 13(2)(a) | Every site | Partly: cron prunes logs, mail, analytics, exports (section 7) | B385b (in flight) |
| R23 | Data protection by design and default | GDPR Art. 25 | Every feature | Largely met: one cookie, no third parties but fonts, `CLIENT_IP_STORAGE`, no IP on comments | P1, P2 |
EXTRA_ROWS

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
| Logging every anonymous visitor's click on the server, with IP | Proof should take no more data than needed; the choice in the visitor's own cookie plus the versioned banner configuration is the EDPB's own example | 05/2020 paras 106 to 108; Garante s. 7.1 |
| Consent for the cookie that stores the consent choice | Recording the choice is a technical use | Garante s. 7.1; taskforce para 30 |
| Consent for the language choice or other interface preferences | Exempt user interface customisation | WP194 s. 5; PECR Sched. A1 para 6 |
| A third party consent manager (CMP) | No law requires one; a built in banner meeting R6 to R9 is compliant. Ad networks may require a certified CMP by contract; that is their policy, not the law | Google's own terms require a certified CMP only for personalised ads in the EEA, UK and Switzerland ([Google AdSense help, a contract, not law](https://support.google.com/adsense/answer/13554116?hl=en)) |
| Switching to `youtube-nocookie.com` and calling it done | The frame still makes the browser call Google; Fashion ID and 2/2023 look at the call, not the domain name | Fashion ID; 2/2023 paras 33, 34 |
| A "Do Not Sell or Share" link on every site | Only a CCPA business that sells or shares owes it; a site with no tracking has nothing to sell | Cal. Civ. Code 1798.135, 1798.140(d) |
| A Data Protection Officer for every blog | Needed only where core activities are large scale regular monitoring or special categories | GDPR Art. 37(1) |
| A network level consent banner on a hosted network | Each blog sets its own storage under its own host; the network host sets only the session cookie | Section 6 |
| Consent for search statistics in the EU | No device storage or identifier, daily aggregates for one site: technical under the Garante's conditions and exempt under the CNIL's | Garante s. 7.2; CNIL 2020-091 art. 5 |
| Blocking the page until the visitor chooses (a cookie wall) | Not merely unnecessary: it makes consent invalid | 05/2020 paras 39 to 41 |
| Pre ticked categories, "legitimate interest" toggles for cookies, an Accept button bigger than Reject | Not merely unnecessary: each makes consent invalid | Planet49; taskforce paras 10, 17, 24 |

### 5.2 Unsettled points and the default chosen

| Point | Why it is unsettled | Default |
|---|---|---|
| A human check widget (Turnstile) on a form | Security processing is a legitimate interest (Recitals 47, 49), and user centric security cookies are exempt (WP194 s. 5), but no authority has ruled on a third party challenge widget under Art. 5(3) | Load the widget only on the forms that use it, only when the site turns it on, and name the provider in the notice. No consent gate. Prefer a provider that uses the data only for the check: Turnstile's own terms say it processes the IP address, TLS fingerprint and user agent to block bots as a processor, but also "to improve Turnstile" as a controller ([Turnstile privacy addendum, a vendor document](https://www.cloudflare.com/turnstile-privacy-policy/), sections 3 and 4), so a site's notice must name Cloudflare for that second purpose. Revisit if an authority rules on such widgets |
| Global Privacy Control in the EU | Art. 21(5) and one non final German ruling on Do Not Track | Read it as a refusal of every optional category |
| First party analytics across the EU | WP194 says not exempt; Italy and France exempt minimised analytics | Trovato ships only search statistics, which meet the Italian and French conditions; any other analytics is a gated script |
| Reject on the first layer | A majority view of authorities, not a court ruling | Always on the first layer |
| The Digital Omnibus proposal | Still in negotiation | Ignore until adopted |

## 6. Many blogs on one install

Accounts and sessions are network wide; content, settings, menus, files and
caches are per blog ([hosted-tenancy.md](hosted-tenancy.md), "Inventory").
The ruling for this work: consent is per blog, so one account decides
separately on each blog it uses; each blog has its own notice and its own
choices; and the network gets no consent layer of its own.

### 6.1 Who is controller of what

| Data | Controller | Why |
|---|---|---|
| A blog's content, comments, members' activity on it, its contact messages, its gated scripts and their consent choices | The blog's owner | The owner decides why the blog exists and what it collects |
| The network account: name, email, password hash, passkeys, sessions, security log, network signup | The network operator | One account works on every blog; no single blog owner decides its purposes |
| The same blog data, as stored and served | The operator as the owner's **processor** | The operator hosts it on the owner's behalf and for no purpose of its own (07/2020 para 40, the hosting example) |

If the operator ever used blog data for a purpose of its own (network wide
analytics, advertising, training), it would become a controller for that
(Art. 28(10)) and would need its own basis, and for any device storage its own
consent on every blog. That is exactly the case the ruling rules out.

### 6.2 Where each setting lives

| Setting | Scope | Store |
|---|---|---|
| Privacy notice location (a path on the blog or an absolute URL) and its version label | Per blog | `site_config`, keyed `(tenant_id, key)`, added to `BLOG_ROLE_KEYS` so a blog owner can set it (`crates/kernel/src/models/site_config.rs`) |
| Gated scripts (name, `https` source, category) | Per blog | A config entity with `tenant_id`, exported with the blog's config |
| Which consent categories are offered | Derived per blog: a category appears only when the blog has a gated script in it, or embeds for "external media" | Computed, not stored |
| Banner texts | Per blog, translatable, with kernel defaults | `site_config` |
| Banner configuration version | Per blog, bumped by any change to scripts, categories or texts | The configuration history table (P5) |
| Search statistics on or off | Per blog | The existing `search` settings key (`crates/kernel/src/search/settings.rs`), already in `site_config` |
| The network's own notice location and version | Network only | `site_config` for the default tenant, network administrators only |
| Consent provider | Network only, and only the built in banner for now | Section 8.1 explains why the slot waits |
| Cookie flags (`COOKIE_SECURE`, `COOKIE_SAME_SITE`), `CLIENT_IP_STORAGE`, retention windows | Network only | Environment, unchanged |

### 6.3 How a choice is scoped

- **A visitor:** per blog and per browser. The choice is a first party cookie
  with no `Domain` attribute, like the session cookie, so it belongs to the
  blog's own host name and no other blog can read it. Two blogs on two
  subdomains of the base domain never share it.
- **A signed in member:** per blog and per account. The browser cookie still
  drives the page, and the choice is also saved against `(account, blog)` so
  it follows the member to another device on that blog and can be shown,
  exported and erased (P7).
- **Pages stay cacheable.** The HTML of a public page is the same for every
  visitor whatever they chose: gated scripts are written inert and the
  built in script activates the accepted ones in the browser. A response that
  sets a cookie is already never cached publicly
  (`crates/kernel/src/middleware/edge_cache.rs`), and the choice cookie is set
  by script, not by the response.

### 6.4 What a member who uses three blogs sees

Say blog A has no gated scripts, blog B has an analytics script, blog C embeds
videos and has a marketing script.

- On A: no banner, ever. A footer link to A's notice, and in the "Privacy
  choices" panel, the list of what A stores.
- On B: a banner the first time, with Accept all, Reject all, Choose, and an X
  that means reject. The choice is saved for six months on this browser and
  against the account for B.
- On C: its own banner, unaffected by what the member chose on B. Videos show
  a placeholder until clicked, unless the member accepted "external media" in
  C's banner.
- On another device: B and C remember the member's choice once they sign in;
  A still shows nothing.
- The account page on any blog shows that blog's choice; on the network host
  it lists every blog's choice. The data export does the same (P7). Deleting
  the account removes every blog's record with it (the erasure registry).

### 6.5 Does "no network consent layer" hold?

Yes, under three conditions, each of which follows from the sources above:

1. **The network host stores nothing optional.** Signup, sign in and network
   administration set only the session cookie, which is exempt (R2).
2. **The operator injects nothing into blogs.** No network analytics, ads or
   tracking on any blog's pages. If the operator ever wanted that, it would be
   a controller for it and would need consent on every blog that carries it,
   which a per blog banner could only collect by naming the operator as a
   separate recipient (Fashion ID, Art. 26). The default rule is simply: do
   not.
3. **Infrastructure cookies are listed.** A CDN or proxy in front of every
   blog may set its own security cookies. Those can be strictly necessary
   security cookies (WP194 s. 5), but they are the operator's choice, so the
   operator lists them in a network cookie table that every blog's notice and
   choices panel shows (P3).

It does not hold for the network account's **notice**: the operator is the
controller of the account, so a person signing up, on the network host or on
any blog, must see the operator's notice as well as the blog's (Art. 13(1)).
That is a notice, not a consent layer (P3).

## 7. What the network operator owes instead of a consent layer

None of this is code; it is what the operator's terms and documents must say.
The plan's P3 adds the one setting it needs (the network notice).

1. **Processor terms with every blog owner** (GDPR Art. 28(3), 28(9)): the
   subject and duration, the nature and purpose, the types of data and of
   people, and the processor's duties listed in section 3.1. A standard
   take it or leave it agreement inside the terms of service is fine for a
   standardised hosting service (07/2020, the cloud example).
2. **A list of sub-processors** with general written authorisation and notice
   of changes (Art. 28(2), 28(4)): the hosting and storage provider, the CDN,
   the mail provider, the AI provider if the network offers one, the human
   check provider if one is turned on.
3. **Its own notice for the network account** (Art. 13): the operator is the
   controller of accounts, sessions, passkeys and the security log. It is
   linked from the network host and from every blog's registration, sign in
   and account pages (P3), since the operator collects the account data there
   (Art. 13(1); WP260 paras 11, 36).
4. **A network cookie table**: the session cookie, and any cookie the CDN or
   proxy in front of the blogs sets, with purpose, lifetime and provider. For
   example Cloudflare's bot management cookie `__cf_bm`, which its own
   documentation says is per site and expires after 30 minutes of inactivity
   ([Cloudflare cookies, a vendor document](https://developers.cloudflare.com/fundamentals/reference/policies-compliances/cloudflare-cookies/)). Every blog's notice and choices panel
   includes it (P3, P6).
5. **Records of processing** (Art. 30(1) as controller of accounts, Art. 30(2)
   as processor for the blogs). Starting rows: accounts and sessions;
   security audit log (365 days, `SECURITY_AUDIT_RETENTION_DAYS`); site log
   (30 days); plugin audit log (90 days); mail bodies (7 days) and mail log
   (90 days); search statistics (90 days, no identifiers); data export
   archives (168 hours); form state (6 hours). B385b's
   `docs/deployment/data-retention.md` becomes the authoritative list.
6. **Breach notice to blog owners** without undue delay (Art. 33(2)), and
   security appropriate to the risk (Art. 32).
7. **Help with requests**: a blog owner must be able to answer a member's
   access, export and erasure requests for their blog (Art. 28(3)(e)). The
   tenant scoped export and the erasure registry already do this (section 9.2).
8. **The written split of roles** from section 6.1, in the terms, so members
   and blog owners can see who answers for what (Art. 26(2) if any processing
   turns out to be joint).
9. **Hosting service duties** under the Digital Services Act, which are not
   privacy law but sit beside it. DSA_TEXT
10. **No device storage or third party script of its own on any blog** (6.5).

What the operator does **not** owe: a banner on the network host (it sets only
the session cookie), consent for the account (contract), or a DPO unless its
core activity becomes large scale monitoring (Art. 37(1)).

## 8. What happens to the two earlier prompts

### 8.1 The consent slot (B322)

| Keep | Drop | Add |
|---|---|---|
| Gated scripts as configuration, rendered inert (`type="text/plain"` with the category in a data attribute), activated in the browser only after consent | The `privacy.consent` slot and the `SLOT_PRIVACY_CONSENT` setting, for now | Gated scripts and their configuration are **per blog** (`tenant_id`), and so are the CSP sources they add |
| HTML identical for every visitor, so pages stay cacheable | The Iubenda plugin | The banner appears only on a blog that has a gated script or an "external media" choice; a stock blog shows none |
| The strict CSP: every new source comes from validated configuration | Per category choices hidden behind a second layer | Reject all and an X that means reject on the first layer (taskforce para 8; Garante s. 7.1) |
| A small built in banner: accept all, reject all, per category, a footer link that reopens it | | A versioned configuration history, and the version in the choice cookie, so a change re-asks and the site can show what was presented (05/2020 para 108) |
| Choice in a first party cookie for six months | | `Sec-GPC: 1` and `navigator.globalPrivacyControl` read as reject all, shown as honoured (11 CCR 7025(c)(6)) |
| Labels translated, keyboard operable, no serious axe violations | | A "Privacy choices" panel on every blog, even with no banner: the cookie table, the notice link, and the search statistics objection switch (R17) |

Why the slot waits. A slot is chosen by an environment variable for the whole
install ([slots.md](slots.md), "The setting"), but on a network the banner
provider would be per blog, and no cited requirement needs an outside consent
manager: the built in banner meets every condition in section 4. The one real
driver is contractual: ad networks require a certified consent manager for
personalised ads (section 5.1). When a site needs that, the slot is designed
then, with a per blog provider choice, and B322's Iubenda work comes back. The
`privacy.consent` line in [slots.md](slots.md) points here.

B322 becomes two prompts, P5 and P6, below.

### 8.2 Consent at registration (B385a)

| Keep | Drop | Add |
|---|---|---|
| A site setting for the notice location and its version, empty by default, with nothing shown when empty | The required "I agree to the privacy policy" checkbox (R13, 5.1) | The setting is **per blog**, plus a network notice for the network account (P3) |
| | The `user_consent_event` table and its `given`/`withdrawn` history for the account | A link to the blog's notice and to the network's notice beside the registration, contact and comment forms (Art. 13(1)) |
| | The re-consent interstitial when the version changes | A one time, dismissible "our privacy notice changed" message per account and blog when the version changes (WP260 paras 29 to 31) (P4) |
| | "Withdraw consent" on the account page, and limiting the account after withdrawal | The member's cookie choices per blog, saved against the account, shown on the account page, exported and erased (P7) |
| The export shows the consent record | Writing `users.consent_given`, `consent_date`, `consent_version` | The export's `consent` object (B382b) is fed from the per blog choices (P7); the three network wide columns are never written and are dropped in a later release (expand then contract) |

`users.data_retention_days` is not consent at all; B385b already gives it a
meaning ("delete what I post after N days") and keeps it.

## 9. The plan

Seven kernel prompts, in order, each under two hours and one merged pull
request, plus amendments to four prompts already queued. P1 to P4 make every
blog compliant with no banner; P5 to P7 are needed only once a blog adds a
script that needs consent, and they are what B322 and B385a become.

### 9.1 Order

| # | Prompt | Waits on | Closes |
|---|---|---|---|
| P1 | Fonts served by the site, Google gone from the CSP | nothing | R4, R23 |
| P2 | The session cookie only where a form needs it, and only for the browser session | nothing | R3 |
| P3 | A privacy notice per blog and one for the network, linked from every page and every form that collects data | nothing (BG4i for blog roles to edit it themselves) | R10, R11, R12, network item 3 |
| P4 | "Our privacy notice changed", once per account and blog | P3 | WP260 paras 29 to 31 |
| P5 | Gated scripts per blog, inert in the HTML, with per blog CSP sources and a versioned configuration | B317a, B364 | R1, R9 (server half) |
| P6 | The built in banner and the "Privacy choices" panel | P5 (and the amended B305b for "external media") | R6, R7, R8, R9, R12, R16, R17 |
| P7 | A member's choices per blog: saved, restored, exported, erased | P6, B382b | R14, R15 |
| later | Drop `users.consent_given`, `consent_date`, `consent_version` | one release after P7 | expand then contract |

Amended, not new: **B305b** (click to load, R5), **B317a and B317b** (human
check limits, R18). Unchanged but relied on: **B364** (jsDelivr leaves the
CSP), **B382b** (the export's `consent` object), **B384a** (merged; the
erasure registry), **B385b** (retention), **B134** (no inline styles), and the
tenancy parts (BG4 merged parts 1 to 6; BG4i blog roles).

### 9.2 In flight pieces and where they are reused

| Piece | State | Reused by |
|---|---|---|
| Data export, `services/data_export.rs`, tenant scoped (B382a, merged #474) | Merged | P7 adds the blog's choices to it |
| The export's `consent` object and format doc (B382b, `docs/user-data-export.md`) | Queued | P7 changes its source to the per blog choices; the key stays |
| Account deletion and the erasure registry, `services/user_erasure.rs`, guarded by `user_data_coverage_test.rs` (B384a, merged #473) | Merged | P4 and P7 register their tables; nothing new deletes accounts |
| Retention enforcement and `docs/deployment/data-retention.md` (B385b) | Queued | Section 7's records of processing; P3's notice guidance points to it |
| Human check slot and Turnstile (B317a, B317b) | Queued | P5 reuses B317a's CSP source function and description validation; P6 lists the provider |
| oEmbed remote media (B305b) | Queued | Amended for click to load; P6's "external media" category |
| CSP without jsDelivr (B364) | Queued | Removes the editor's last third party request |
| Image metadata stripping (B380a, B380b) | Running and queued | Data minimisation for uploads (Art. 25); nothing to add |
| Tenancy: per blog `site_config`, menus, tiles, plugin variables, caches (BG4c to BG4h, merged) | Merged | P3, P5, P6 store per blog settings there |
| Tenancy part 7, blog roles (BG4i) | Not started | Lets blog owners edit P3 and P5 settings; until then network administrators do |
| Edge caching (`middleware/edge_cache.rs`, B303, merged) | Merged | P5 and P6 keep public HTML identical so it stays cached |
| Search statistics settings (`search/settings.rs`) | Merged | P6's objection switch |
| Mail preferences and unsubscribe (`user_mail_preference`) | Merged | Unchanged; any future marketing mail is opt in (ePD Art. 13) |

### 9.3 The prompts

**P1. Fonts served by the site.**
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
- Acceptance: `Set-Cookie` for `id` has no `Max-Age` or `Expires`; a session idle past 24 hours is still refused by the server; an anonymous GET of a plugin route whose response holds no token (for example `/groups`) sends no `Set-Cookie`, and `/contact` still does and still submits; the edge cache tests that count cookies are updated with the reason; `performance_test` counts updated if they move.
- Also: the login form's "Remember me" box does nothing today. If it is ever built, the box itself labelled "uses cookies" is the consent for the long lived cookie (WP194 s. 3.2); this prompt does not build it.

**P3. A privacy notice per blog, and one for the network.**
- Goal: every page of every blog links that blog's notice, and every form that collects personal data links the notices of whoever controls it.
- Extends: `site_config` per tenant (`get_for_tenant`, `set_for_tenant`), `BLOG_ROLE_KEYS`, the site settings form, the footer block of `templates/page.html`, the registration form in `routes/auth.rs`, the comment form, the external login pending form.
- Settings: `privacy_notice` (a path on the blog or an `https` URL) and `privacy_notice_version` per blog; `network_privacy_notice` and its version for the default tenant, network administrators only. Empty means no link, exactly as today.
- Shows: a "Privacy" footer link on every page when set; on registration and external login, one line linking the blog's notice and, in host mode, the network's; on the comment form, the blog's; a status report warning for a blog with registration or a contact form and no notice. Plugin forms are covered by the footer link on the same page.
- Must not rebuild: menus (a blog may still add its own footer links), the settings storage, the forms pipeline.
- Waits on: nothing. BG4i later lets blog roles write the two keys.
- Acceptance: with nothing set, pages and forms are byte identical to before; with a blog notice set, the footer link and the registration line appear on that blog and not on another; in host mode the registration line also links the network notice; tenant isolation test rows for both keys; the docs page for site builders lists what the notice must contain (section 3.1) and links section 2.1's cookie table.

**P4. "Our privacy notice changed", once.**
- Goal: when a blog's or the network's notice version changes, each signed in account sees a short message with a link the next time it opens a page there, once (WP260 paras 29 to 31).
- Extends: P3's settings, the flash message rendering in `routes/flash.rs`.
- Stores: `(user_id, tenant_id, notice, version, seen_at)`, registered in `services/user_erasure.rs` and included in the export.
- Must not rebuild: flash messages, the export builder, the registry.
- Must not: block any page, ask for agreement, or show anything on a first visit.
- Waits on: P3.
- Acceptance: changing the version shows the message once per account and blog, not on another blog; a new account sees nothing; `user_data_coverage_test` passes with the new table; the export lists the versions seen.

**P5. Gated scripts per blog.**
- Goal: a blog can add third party scripts that are written into every page inert, with the blog's CSP allowing exactly their origins, and every change kept as a numbered version.
- Extends: B317a's function that appends validated sources to the CSP, made per request from the resolved tenant; B317a's description validation for URLs; the config entity export and import; the forms pipeline for one admin page.
- Stores: a `gated_script` config entity with `tenant_id` (name, `https` source, category from `analytics`, `marketing`, `preferences`, optional `async`, `defer`), and a configuration history (`tenant_id`, version, the full configuration and banner texts as JSON, created).
- Must not rebuild: the CSP builder, URL validation, config export, the edge cache.
- Waits on: B317a and B364 merged.
- Acceptance: a configured script appears as `<script type="text/plain" data-consent-category="analytics" data-src="…">` and never executable; anonymous HTML is byte identical for every visitor; blog A's CSP lists A's origins and blog B's does not; a non `https` source, inline code or a disallowed attribute is refused; each change adds one history row; tenant isolation rows; no inline style (B134).

**P6. The built in banner and the "Privacy choices" panel.**
- Goal: on a blog with gated scripts, a banner that meets R6 to R9; on every blog, a panel that says what the blog stores and lets the visitor change their mind.
- Banner: Accept all, Reject all and Choose on the first layer, equal in size and contrast; an X that rejects; categories off until switched on; text from per blog settings with kernel defaults, translated.
- Choice: a host only first party cookie (`consent`), set by the script, holding the accepted categories, the configuration version and the date, kept six months; a newer configuration version asks again.
- Panel: a footer "Privacy choices" link on every blog opens it; it lists the kernel cookies (section 2.1), the network's extra cookies (a network setting for CDN cookies), the blog's gated scripts by provider, purpose and category, the notice link, and a switch to object to search statistics (on by default; when off, `scolta.js` sends no beacon).
- Signals: `Sec-GPC: 1` or `navigator.globalPrivacyControl` means reject all, no banner, and the panel says the signal was honoured.
- Extends: P5's inert scripts, P3's footer, `static/js/scolta.js`.
- Must not rebuild: the slot registry, the edge cache, interface translation.
- Waits on: P5. The "external media" category (accepting loads embeds without a click) waits on the amended B305b; if B305b lands later, it adds the category.
- Acceptance (browser tests): no banner on a blog with no gated script; on one with a script, accept loads it, reject and X do not, nothing loads before a choice; the choice cookie has no `Domain` and expires in six months; a configuration change asks again; with GPC on, the script never loads and no banner shows; the panel's objection switch stops the search beacon; the HTML is byte identical with and without the cookie; zero serious or critical axe violations; one static script file and no inline script or style.

**P7. A member's choices per blog.**
- Goal: a signed in member's choice on a blog is kept against the account and that blog, restored on another device, shown on the account page, exported and erased.
- Stores: `consent_choice` (`user_id`, `tenant_id`, categories, configuration version, decided at), one row per account and blog, replaced on each decision; only the current row, since the configuration history (P5) already shows what was presented.
- Extends: P6's script (a CSRF protected same origin call when signed in), the export's `consent` object from B382b (now a list of this blog's choice, or every blog's on the network host), `services/user_erasure.rs`.
- Must not rebuild: the export builder, the erasure path, the banner.
- Must not write: `users.consent_given`, `consent_date`, `consent_version`.
- Waits on: P6, B382b.
- Acceptance: deciding on blog B while signed in writes one row for B only; signing in on a second browser applies B's choice and shows no banner there; blog C is unaffected; the account page shows the choice and a link to change it; the export on B shows B's row and on the network host every row; deleting the account removes all rows (`user_data_coverage_test`); signing out leaves the browser cookie alone.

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
  (it would set `cf_clearance`); P6's panel names the provider. No consent gate
  (section 5.2).
- **B322 and B385a.** Replaced by P5, P6 and P3, P4, P7 as section 8 says. Do
  not run either as written.
