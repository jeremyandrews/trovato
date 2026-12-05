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
referenced item the visitor may not view is left out with all its files. Access
for the referenced items is decided as one batch, so the number of database
statements does not grow with the number of references.

The stock theme shows a referenced image as an image, lazily loaded, in the
image style the reference field's settings name with `image_style`, else at
its original size. Any other file of a referenced item is a link named by its
filename, beside the image when the item has both. A referenced item with no
file links to its page. Templates can ask
for any image style with the new `image_style_url(file=..., style=...)`
function, which needs no database lookup.

The media plugin granted a media item's author access to it by comparing user
ids alone. An anonymous visitor's id is the nil id, which is also the author
of every media item written without an author, such as one imported from
config. So an unpublished media item of that kind, and its file, was open to
anonymous visitors. The grant now needs a signed in author.
