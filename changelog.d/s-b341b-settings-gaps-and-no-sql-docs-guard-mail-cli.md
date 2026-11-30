A network operator sets one blog's own mail limits and keeps addresses off
the mail with the command line now: `trovato mail limits <blog>
[--hourly N] [--daily N] [--transactional-hourly N] [--clear]` shows or sets
the limits that override the `MAIL_BLOG_*_LIMIT` defaults for that blog, and
`trovato mail suppress <address> [--detail note]` and `trovato mail
unsuppress <address>` change the network wide suppression list. Before this
`docs/deployment/mail.md` gave an `UPDATE tenant` and an
`INSERT INTO mail_suppression` to run by hand. Each command goes through a
kernel function in `services::mail_worker` that checks its input (a known
blog, a valid address, a short note without control characters), leaves the
rest of the blog's data alone, and writes the change to the site log. These
are network settings with no blog admin page to belong on, which is why they
are commands.

`trovato mail limits` with no blog lists the blogs by machine name, and
`trovato mail suppressed <address>` says whether and why an address is on the
list. Limits written by hand before this are read key by key, as the workers
read them, so changing one limit keeps the others. `suppress` on an address
that is there for a complaint, which stops bulk mail only, widens it to all
mail. The site log keeps suppressed addresses masked.
