An item page shows a File field as the file it holds. An image is shown as the
image, with the alt text set on the file in the media library, or the item's
title when the file has none, and any other file as a link to it named by its
filename, with its size beside it. A field that holds several files shows each
one. Until now the page printed the stored file id, a string such as
`Image: 0193…`, because the renderer had no case for File fields and treated
the value as plain text.

A file the visitor may not download is left out of the page, by the same rule
the file address applies, and so is its id. The files a page shows are looked
up together, in the lookup the page already made for themes, so a page with
many files costs no more queries than a page with one. The revision preview and
the form preview show File fields the same way.
