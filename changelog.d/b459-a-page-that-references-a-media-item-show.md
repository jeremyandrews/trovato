A page that references a media item shows the media item's image. Before, it
printed the media item's id as text.

The root cause was in the item page. Each referenced item reached the template
as three keys only: its id, its title and its type. Files were resolved only
for the item being viewed, so the files of a referenced item never reached the
template at all. Now each referenced item also carries its own files, each
with its address, type and alt text. The alt text is the media item's alt
text, else the alt text on the file, else the media item's title. The files of
referenced items go through the same lookup and the same access rule as the
page's own files. A file the visitor may not download is left out, and a
referenced item the visitor may not view is left out with all its files. Ten
references cost the same number of database statements as one.

The stock theme shows a referenced image as an image, lazily loaded, in the
image style the reference field's settings name with `image_style`, else at
its original size. A referenced item with another kind of file links the file
by its name. Any other referenced item links to its page. Templates can ask
for any image style with the new `image_style_url(file=..., style=...)`
function, which needs no database lookup.
