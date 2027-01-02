## Each hosted site has its own stages

**Who this affects:** installs with more than one site that have a stage beside Live. A
single site install has nothing to do and sees no change.

`trovato migrate` gives each site its own copy of every network stage it has something in
(content, changes to content, addresses, menu links, deletions, configuration, or a publish
that can be undone), with the stage's name, visibility and order, and moves what the site
had there to the copy. When the network's default stage is not Live, every site gets a copy
of it as its own default, so new content lands where it did. Every site also gets a copy of
each stage that a transition of the editorial workflow (`workflow.editorial`) names, also
where it has nothing in it: the workflow applies on a site between Live and these copies, so
its editors keep the moves they have. A stage nobody needs there can be deleted. Nothing is published and
nothing on Live changes. The stages themselves stay the main site's, with what the main
site has in them. A publish of several sites becomes one record for each, which each site
undoes by itself.

**Who may work in them changes.** Each site's `owner` role is given `administer site stages`,
`use stages` and `publish stages`. Publishing a site's stage from the main site is no longer
possible: its owner does it on the site's own address, or an operator with
`trovato stage --site <machine name> publish`. Roles of the network give none of the three
on a site, and a grant of `use stages` or `publish stages` that a site's role held without
effect is removed: give it again on the site if it is wanted.

**The migration** moves content 5,000 items at a time, each with its translations, addresses,
references and pending changes, and each batch committed by itself. Three steps are one
statement or one transaction each, whatever their size: what items on Live still hold for a
stage, the publish records, and the last step, which waits for the saves under way and holds
new ones back while it looks for leftovers (0.1 seconds with 100,000 items). It goes on where
it stopped if it is interrupted, and it took 10 seconds for 100 sites with 100,000 items in
one stage.

It needs no downtime. The release before can go on serving and saving: what it saves for a
site into a network stage is kept in the site's copy. Until it is replaced it shows the
content of sites under the copies' generated names (below), and a save waits while its batch
is moved. Do not publish or undo a stage meanwhile: a publish from the main site finds nothing
any more of the sites that have moved, and an undo that holds a site's content is refused. A
staged change of a page on Live whose address is set back to the one on Live in that time keeps
its staged address: set it again afterwards. Once
the migration is done, a save of the release before from a form that was opened earlier and
names a network stage is refused.

**What earlier releases left** goes through as it is. Two pages of a site at one address, one
on Live and one staged, keep it both. The stage's review does not count that as a conflict, and
publishing it fails and changes nothing, as in the release before: give one of the two another
address first. A menu link under one of another stage stays there, and a publish holds it back until
you give it another parent. A `workflow.editorial` that cannot be read is no workflow, as it is
for the kernel. A tag that somebody made a stage of by hand on one site becomes the main site's,
and a copy of a stage that is public while Live is not is internal.

**If it waits:** the first and the last step need every table of content for a moment, and the
third the publish records. Each tries for some seconds, keeps saves waiting for two seconds of
them at most, lets go, and starts again, twenty times in all, which takes two to four minutes. So it gets past
writers that are always at work and a vacuum, and not past one transaction that lasts longer, such
as an import or a session somebody left open. The log says at each try which process holds what.
After the last try `trovato migrate` fails, with nothing of that step done and the steps before it
kept: end that process or wait for it, and run `trovato migrate` again, which goes on from there.

An index that is being built with `CREATE INDEX CONCURRENTLY` at that moment may be ended by the
database and left `INVALID`. Drop it and make it again. Trovato makes its own again by itself.

**Going back to the release before** needs no step. It lists the stages of every site
together on the main site, a site's own under a generated name (`s_` and 32 letters and
digits), and can publish them. New content of a site goes to that site's own default. The
editorial workflow names none of those stages there, so on a site only somebody the workflow
does not bind can move content out of one, and a move of a site's content into a network
stage is refused, until you go forward again. Do not rename or
delete those stages there.
