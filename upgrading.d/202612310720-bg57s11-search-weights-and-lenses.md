## Every site has its own search weights and lenses

**Who this affects:** an install with more than one site, and a script that
relies on a weight or a lens of the main site reaching the others. A single site
install shows and exports what it did.

**What to do:** nothing beyond the ordinary upgrade. This change needs no planned
downtime of its own. Other changes in this release do, so v0.107.0 and earlier
cannot run on the upgraded database. A server built from `main` shortly before
this change can, beside the new one or after going back to it: change no search
weight and import no lens on such a server (see below).

- Every site finds and draws after the upgrade what it did before. Each gets its
  own copy of the search weights and lenses you had set, for the content types it
  has. From then on a change on the main site is the main site's alone. To give
  one to another site, import it there with
  `trovato config import <directory> --site <site>`, or give the site the main
  site's content type again with
  `trovato site adopt-template <site> item_type <type> --replace`, which also
  replaces the type's fields and settings.
- With `PAGE_CACHE_TTL` set (it is off by default), a page of another site cached
  before the upgrade can stay as it was for up to that time.
- A weight changed on the search page of an old server does nothing to search for
  a content type that had weights at the upgrade: search reads each site's copy,
  on old and new servers alike, and the old page writes the row from before. The
  old page shows the change all the same. A lens imported by an old server shows
  on the old servers alone. What an old server writes
  counts as shipped, so after you upgrade again both stay hidden behind the sites'
  copies, and only a site without one reads them: make the change again on the new
  release.
- A lens you had stored for a content type that no site has is kept in the
  database, but no site draws or exports it, and a content type made with that
  name later starts without it. A config set that still holds its file is refused:
  remove the file, or add the content type.
- A plugin of your own that ships a lens or a search weight: a site that got a
  copy at the upgrade keeps it, and a later version of the plugin does not change
  it there. For search weights, "Go back to the shipped weights" on the type's
  search page follows the plugin again. For a lens no page or command does: delete
  the site's copy and restart the servers.

  ```sql
  DELETE FROM site_lens_config
  WHERE item_type = '<type>' AND lens = '<lens>'
    AND tenant_id = (SELECT id FROM tenant WHERE machine_name = '<site>');
  ```
- Where a plugin from outside this repository is installed, nothing says for
  certain whether it shipped a weight or a lens or you set it. One in doubt is
  copied to every site and also kept as shipped, so a site you make later reads it
  too. These list what counts as shipped:

  ```sql
  SELECT item_type, lens FROM lens_config WHERE NOT superseded OR shipped IS NOT NULL;
  SELECT bundle, field_name, weight FROM search_field_config WHERE NOT superseded;
  ```

  If one is yours and not the plugin's, take it away from later sites and restart
  the servers. The sites that have a copy keep it.

  ```sql
  UPDATE lens_config SET superseded = TRUE WHERE item_type = '<type>' AND lens = '<lens>';
  UPDATE search_field_config SET superseded = TRUE
  WHERE bundle = '<type>' AND field_name = '<field>';
  ```
- `trovato config import` refuses a set with a lens for a content type that does
  not exist before it writes anything. It used to stop halfway. A lens may name
  another lens of the set, or one stored already, in any order.
- A search weight in a config set can be `none`: the site took a shipped weight
  away.
