A comment needs a subject or a body now, not always a body. Older sites such as
Drupal 4 and 5 stored comments that had a subject and nothing else, and a site
migrated from one could not import them: `trovato import` refused each with
"body is required". The comment forms and the JSON API refused the same comment
with "Comment body cannot be empty", and the rule was written out separately in
each place (import, the new comment path, the edit form, the JSON edit, the
moderation form), so it could not be changed in one.

There is now one rule, `require_subject_or_body` in `models/comment.rs`, and
every one of those paths asks it. A comment with a subject and an empty or
absent body is imported, posted and saved, its body stored as the empty string.
A comment with neither is still refused everywhere: an import report lists it
as `a comment needs a subject or a body`, and the forms and the JSON API say
"A comment needs a subject or a body." The model asks the same rule again
where it writes, with the row locked, of what it would store: a JSON edit that
leaves one field out keeps that field as it is at the moment of the write, so
two edits saved at once, one clearing the subject and one the body, cannot
together leave a comment with neither. The body field on the comment, edit
and moderation forms is no longer marked required, and the JSON API takes a
post with no `body` key.

A subject only comment renders cleanly: the thread and the single comment view
print no empty body wrapper, the moderation list shows no empty preview, and
the author's notification mail quotes the subject where it would quote the
body. The progressive comment form script now sends the subject with the body
too; it had posted the body alone, so a subject typed with JavaScript on was
lost. No migration: the `body` column stays `NOT NULL`.
