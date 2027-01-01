# What your site's search finds first

Search reads the title, every text field and every published comment of your
content. What comes first is up to you: give a field a weight, and a match in
it counts for more. The weights are your site's own. What you change moves
nothing on another site.

Open **Structure**, then **Content types**, then a type's **Manage fields**, and
follow **Search config**. The table shows the weight of each field:

- **A** is the highest. The title is always A.
- **B** and **C** are in between.
- **D** is the lowest, and what a text field has until you give it another.

## Give a field a weight

Choose the field under **Weight a field**, pick a weight and click **Set
weight**. Your content follows when the site's scheduled tasks run next. To have
it at once, click **Reindex all content** on the same page.

To take a weight away, or to choose another for a field that has one, follow
**Remove the weight of** beside the field.

## Go back

A type may come with weights that a plugin chose. They hold until you change
one. From then on only your own weights count for that type, and an update of
the plugin no longer changes them.

**Go back to the shipped weights** gives yours up. It is on the page once your
site has weights of its own for that type, and asks before it does anything.

## Leave a type out of search

**What site search includes**, at the top of the same page, takes a whole type
out of search, or its comments only.

A search finds a post by its own words and by those of its comments together. A post
that has all the words itself comes before one whose comments help. Comment types have no
search page: what people write in comments counts the same everywhere.
