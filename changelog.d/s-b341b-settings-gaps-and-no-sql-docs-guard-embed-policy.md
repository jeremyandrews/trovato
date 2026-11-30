Which content types embed when they are saved, rather than from the queue, is
set from the admin now: **Configuration > Search settings**
(`/admin/config/search`) has an **Embedding** section with one **Embed when
saved** box per content type. Before this the only way was an
`INSERT INTO site_config` that `docs/plugin-queue.md` printed. The form goes
through the form pipeline, takes `administer site` like the rest of the page,
refuses a type the site does not have, and saves through
`EmbedPolicy::save`, which the item save path reads on every save. It is a
form of its own, posted to `/admin/config/search/embedding`, so saving the
ranking settings never changes it. For a scripted setup the same setting was
already importable as `variable.embed_policy.yml`; the docs now say so.
