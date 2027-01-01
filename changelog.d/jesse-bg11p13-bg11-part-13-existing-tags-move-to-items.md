A site can give its tags fields of its own. The tag add and edit forms under
**Structure, Categories** show every field the category's tag type adds, below
the tag's own, built as on every item form, and save the tag through the tag
writes of the item service: the type's field checks judge each value and a
refused one is shown again beside its field, the label, parents and fields are
one revision, and the edit form links to the tag's revisions. The forms keep
their ids, `category_tag_form` and `category_tag_delete_form`, and the names of
their own fields.

`/item/<id>` of a tag with no page of its own now answers 301 to its category's
tag list for a viewer who may open that list, where it answered 404 to everyone;
anyone else still gets the 404. A tag's config file carries the values of its
added fields under `fields`, and only when it has any, so the file of every
other tag is as before. An import checks those values as the form does and
fails, writing nothing, on one the field refuses; a file without the key leaves
the stored values alone. A Media field on the tag form offers the media its
editor may choose. An edit that leaves the parent selector at the parent it
shows keeps every parent the tag has, a second one and one in another category
included.