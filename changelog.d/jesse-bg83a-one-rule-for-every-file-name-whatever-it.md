A file with any valid name, shown in an item's text, now gets its media item,
is referenced by the item and is served to its visitors. The root cause: the
reader of file addresses in text stopped at the first character outside ASCII
letters, digits and `/ _ - . ~` and never decoded, so `IMG_2459 (1).jpg` and
`IMG_2459%20(1).jpg` were both read as `IMG_2459`, which names nothing, and a
name with `..` anywhere was refused; copies of that rule in SQL, in erasure
and in the printers disagreed with each other. One module
(`crate::file::address`) now reads, decodes, encodes, checks and resolves every
address, the longest candidate that is a stored file of the item's site
winning, with accents typed either way matching a single file.
`trovato references rebuild` now gives files their media items before it
writes references, which repairs sites where such files were skipped. Comment,
tag and tile saves give the files their text shows a media item as other items
do.
