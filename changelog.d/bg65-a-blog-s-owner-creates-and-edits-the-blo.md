A site's owner now administers the site's own group types. The new site
permission `administer site group types` is seeded on every new site's `owner`
role, and a migration gives it to every existing site's owner. On the site's
own host it opens the `trovato_groups` type screens (`/admin/structure/group-types`,
adding a type, its settings and its roles) and their admin link, where the
`group-api` calls list and save the site's own types only: a network type or
another site's shows as not found, and each type the site adds gets the site's
own item type. A new site type whose name a network item type already uses is
refused with the name clash item types give. `administer group types` stays
network only, since a network group type reaches every site; on a site's host a
gate that names it is decided by its site counterpart
(`models::role::permission_here`). A single site and the network host are
unchanged.
