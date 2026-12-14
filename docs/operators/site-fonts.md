# Site fonts: installing a font for one blog

This is the official process for getting a font outside Trovato's bundled set
onto a blog. It is written for a network operator who has never done it. The
design, and the reasons for each rule, is in
[docs/design/themes.md](../design/themes.md#site-fonts-installed-by-the-operator).
The commands named here are built by the parts of that design's part plan (n).
Until they land, the whole process cannot be run: do not install a font by hand,
because the kernel has no way to load or serve it yet. Only the request, the
reading of the licence and the record can be done today.

Owners cannot upload fonts. A font reaches a blog only through you.

## What you must never do

- Never serve a font from a third party host, and never add a font source to
  the content security policy. Fonts are served by Trovato from your own disk.
- Never put a licence document under `static/`, a theme, `FONTS_DIR` or any
  directory the web server serves.
- Never offer a commercial font to a blog whose domains the licence does not
  name. The offer is refused if you try, and that refusal is correct.
- Never judge a licence by what the check says. The check holds you to what you
  recorded. Reading the licence is your job.

## 1. Who may ask

A blog owner asks you, the network operator, in writing (mail or your support
channel). Nobody else's request starts the process, and the request is kept
with the font's record.

## 2. What the owner gives you

1. The font files **as the licence allows**, in WOFF2, roman and italic if the
   family has both. If the foundry sent TrueType or OpenType files, the licence
   must allow conversion; ask the owner to get the WOFF2 from the foundry. The
   kernel never converts a font.
2. The licence document, as a file, and the name of the licensee.
3. Every domain the blog is served on, including its custom domains, and any
   the owner plans to add. A commercial licence names domains; a font offered
   to a blog on any other domain is refused.
4. Whether the licence sets a page view limit, and what it is.
5. The licence's start date and any expiry or renewal date.

If anything is missing, reply with what is missing. Do not guess.

## 3. Checks before install

Make a working directory for the request and put the files there. Then confirm,
and write the answer in the record (step 4):

1. **Licence record complete.** Licensee, document, domains or limit, dates. For
   an open font (SIL OFL 1.1, Apache 2.0, MIT or CC0) the full licence text
   beside the files and the source of the files with a checksum.
2. **You have read the licence.** If you are unsure whether it covers a hosted
   blog served from your network, or covers web use at all, stop and ask the
   foundry or your own adviser. Trovato cannot answer this.
3. **Files parse.** `trovato font check <directory>` parses every file with the
   same parser the kernel uses at start up and refuses anything malformed, over
   300 KB (600 KB for a family), not WOFF2, or with an empty character map.
4. **Coverage and metrics.** The same command prints Latin Extended A coverage
   (full, or the missing characters, which go in the record as the gaps) and
   the fallback metrics it computed. Look at the gaps against the blog's
   language. An owner writing in Polish needs the Polish letters.
5. **Budget fits.** The command prints the font's weight against each theme's
   budget with the theme's own faces. Tell the owner in plain words (for example "This font adds 90 KB, so with this theme your pages load 140 KB of fonts"), and if it fits no
   theme the owner wants, stop here and tell them.

## 4. Sign off

You, the network operator, sign off by writing your name and the date in the
record's `signed_off_by` and `checked_on`. The person signing is named, never
"operations". If someone else read the licence for you, say who in a note next
to your name. A record without a name is refused.

## 5. Install

1. Put the font's directory (`<id>/`, with its WOFF2 files and `font.toml`)
   under `FONTS_DIR` on the machine that builds your deployment's files, and the
   licence document under `FONT_LICENCES_DIR` (readable by the Trovato user only,
   not by the web server).
2. Ship both to every node, the same way you ship a theme offered through
   `themes_extra`: on the hosted install, into `fonts-extra` beside
   `plugins-extra`; on AWS, with the rest of the install's files. A font that
   is on one node and not another renders as not installed on the second.
3. `trovato font install <directory>` (part (n4a)) runs the checks again against
   the installed copy and records the licence document's checksum. A running
   kernel reads its fonts only at start up, so a new font, or a renewed or
   replaced one, reaches a node when that node restarts.
4. Restart every node (a rolling restart is fine), then run `trovato font list`
   on each and confirm the font appears with its licensee, domains and the check
   marks. Do not offer the font until every node shows it: `trovato font offer`
   refuses a font missing from the node it runs on, but only you can confirm the
   others. A node whose copy fails its checks shows the font as unavailable and
   serves nothing for it, and offers already made stay in place.

## 6. Offer

`trovato font offer <id> <blog>` sets the blog's `fonts_extra`. The command
runs the offer check: for a commercial font, every host the blog answers on
must be inside the licence's domains. A refusal names the host. Fix it by
adding the domain to the licence (a licence change, with the foundry), or do
not offer the font to that blog. Do not edit the licence record to widen the
domains unless the document says so.

Then tell the owner the font is offered. In the admin, under Appearance,
Customise, Type, they see it under "Fonts for your site" for any theme and
choose it for headings or body text.

If the licence has a page view limit, put the review date in the record
(`review_by`) and check the blog's views against the limit on that date.
Trovato does not count views for you.

## 7. Removal

Withdraw a font when the owner asks, the licence ends (`expires_on`), the
domain changes, or the record fails the check.

`trovato font withdraw <id>` removes it from every blog's `fonts_extra`. A blog
that used it shows the theme's default font for that setting at once, with no
broken page. The owner sees a notice in the admin, and the command
lists the blogs that were using it and mails each owner. The owner's choice is
kept, so offering the font again restores it. After withdrawing, delete the
files from `FONTS_DIR`, and keep the licence document and record for as long as
your own rules require.

## Worked example: a brand font for one company blog

The names here are fictional and no licence text is quoted.

Harbour Lines Ltd runs a blog on your network at `news.harbourlines.test`,
with the custom domain `harbourlines.test`. Its owner, Mara, has bought a web
licence for a typeface the licence calls "Harbourline Text" for those two
domains from a foundry, and asks you by mail to use it.

1. **Request.** Mara's mail is saved as `harbourline-request.eml`.
2. **What Mara sends.** `HarbourlineText-Roman.woff2`, `HarbourlineText-Italic.woff2`,
   the licence as `harbourline-2026-licence.pdf`, the licensee "Harbour Lines
   Ltd", the domains `harbourlines.test` and `news.harbourlines.test`, no page
   view limit, expiring 2027-12-31.
3. **You read the licence.** It names those two domains, covers web use on
   them, and allows hosting by a service provider on the licensee's behalf. You
   are content. (If it did not mention a provider, you would ask the foundry
   before going on.)
4. **Prepare the directory.**

   ```
   harbourline/
     harbourline-text-roman.woff2
     harbourline-text-italic.woff2
     font.toml
   ```

   `font.toml` names the id `harbourline`, the family "Harbourline Text",
   category `sans`, the two files with their checksums, `kind = "commercial"`,
   licensee, `allowed_domains = ["harbourlines.test", "news.harbourlines.test"]`,
   `expires_on = "2027-12-31"`, `checked_on = "2026-12-14"` and your name in
   `signed_off_by`. The PDF goes to `FONT_LICENCES_DIR` as
   `harbourline-2026-licence.pdf`.
5. **Check.** `trovato font check harbourline/` prints: both files parse; sizes
   71 KB and 74 KB; Latin Extended A "gaps": two characters, listed by the command, which you copy into
   `gaps` after confirming Mara's posts do not use them; metrics computed against
   Arial; weight with the theme Mara uses 145 KB, over that theme's budget, so she must choose a theme whose budget allows it or use the font for headings only. You tell
   her so in the reply.
6. **Install and ship.** Copy the directory and the PDF to the nodes with your
   usual deployment, run `trovato font install harbourline/`, restart each node, then
   `trovato font list` to see `harbourline` with its licensee and domains.
7. **Offer.** `trovato font offer harbourline news-harbourlines` (the blog's machine name, the one it was created with by `trovato blog create`; its hosts are `news.harbourlines.test` and `harbourlines.test`, both named by the licence). The command
   checks both hosts of the blog against the licence and accepts.
8. **Tell Mara.** She opens Appearance, Customise, Type, picks "Harbourline
   Text" under "Fonts for your site" for headings, and sees the preview.
9. **Later, a new domain.** Mara adds `shop.harbourlines.test`. Adding the
   domain to the blog is refused because the licence does not name it. She asks
   the foundry to extend the licence; you update the PDF, its `document_sha256`, `allowed_domains` and
   `checked_on`, and run install again.
10. **End of the licence.** On 2027-12-31 the font is treated as withdrawn. If
    Mara has renewed, you set the new `expires_on` and run install; otherwise
    run `trovato font withdraw harbourline`, Mara's pages use the theme's font,
    she gets the notice and you delete the files.
