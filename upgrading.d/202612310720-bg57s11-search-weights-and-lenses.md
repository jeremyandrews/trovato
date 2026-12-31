## Every site has its own search weights and lenses

**Who this affects:** an install with more than one site, and a script that
relies on a weight or a lens of the main site reaching the others. A single site
install shows and exports what it did.

**What to do:** nothing beyond the ordinary upgrade. It needs no planned
downtime, and a server of the previous release can run beside the new one.
Change no search weight and import no lens while both run: what an old server
writes then counts as shipped, for every site.

- Every site finds and draws after the upgrade what it did before. Each gets its
  own copy of the search weights and lenses you had set, for the content types it
  has. From then on a change on the main site is the main site's alone. To give
  one to another site, import it there with
  `trovato config import <directory> --site <site>`, or give the site the main
  site's content type again with
  `trovato site adopt-template <site> item_type <type> --replace`, which also
  replaces the type's fields and settings.
- If you go back to the previous release, it reads the weights and lenses as they
  were before the upgrade, for every site.
- A plugin of your own that ships a lens or a search weight: a site that got a
  copy at the upgrade keeps it, and a later version of the plugin does not change
  it there. To follow the plugin again, use "Go back to the shipped weights" on
  the type's search page.
- `trovato config import` refuses a set with a lens for a content type that does
  not exist before it writes anything. It used to stop halfway.
- A search weight in a config set can be `none`: the site took a shipped weight
  away.
