## Each media item counts its uses

**Who this affects:** a site with media items that other items use.

**What changed:** the count of every use of a media item, `media_uses`, is kept
in `item_aggregate` from this release on, and the media item's page shows it to
holders of `administer media`. The uses stored before the upgrade are not in it.

**What to do:** after the upgrade, run `trovato aggregates rebuild media_uses`
once. It runs beside the site, and a second run changes nothing. Until it has
run, a count may read lower than the "Used in" list below it; nothing else
reads the count.
