## Each hosted site has its own stages

**Who this affects:** installs with more than one site that have a stage beside Live. A
single site install has nothing to do and sees no change.

`trovato migrate` gives each site its own copy of every network stage it has something in
(content, changes to content, addresses, menu links, deletions, configuration, or a publish
that can be undone), with the stage's name, visibility and order, and moves what the site
had there to the copy. When the network's default stage is not Live, every site gets a copy
of it as its own default, so new content lands where it did. Nothing is published and
nothing on Live changes. The stages themselves stay the main site's, with what the main
site has in them. A publish of several sites becomes one record for each, which each site
undoes by itself.

**Who may work in them changes.** Each site's `owner` role is given `administer site stages`,
`use stages` and `publish stages`. Publishing a site's stage from the main site is no longer
possible: its owner does it on the site's own address, or an operator with
`trovato stage --site <machine name> publish`. Roles of the network give none of the three
on a site, and a grant of `use stages` or `publish stages` that a site's role held without
effect is removed: give it again on the site if it is wanted.

**The migration** moves rows 5,000 at a time, each batch committed by itself, and goes on
where it stopped if it is interrupted. It needs no downtime. Run it while nobody publishes a
stage: a publish of a site's content from the main site by the release before finds nothing
of the site there any more.

**Going back to the release before** needs no step. It lists the stages of every site
together on the main site, a site's own under a generated name (`s_` and 32 letters and
digits), and can publish them. New content of a site goes to that site's own default. Do not rename or
delete those stages there.
