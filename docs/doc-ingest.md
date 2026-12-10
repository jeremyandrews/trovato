# Document ingest

The `trovato_doc_ingest` plugin turns an uploaded document (DOCX, ODT or a
PDF with a text layer) into Markdown in a long text field of the same item.
Search reads text fields, so a word that appears only inside the attached
document becomes findable once the conversion has run.

The plugin is off by default. Enable it on **Administration, Plugins**.

## Setting it up

1. Give the content type a File field for the document and a long text field
   for the result.
2. Open **Administration, Configuration, Document ingest**
   (`/admin/config/content/doc-ingest`). It needs the `administer doc ingest`
   permission.
3. Choose the content type, then the File field and the long text field. Only
   the type's File fields and long text fields are offered. A new mapping is
   enabled.

A mapping can be disabled, enabled again or removed from the same page.
Removing it leaves the text already written where it is.

## What happens to an upload

Whenever an item is saved with a document in a mapped File field that the
plugin has not converted yet (a new item, or a replaced file), the plugin
queues a job and records the status `queued`. The queue runner
(`trovato queue-runner`, or cron) runs the job, which:

- reads the item again and drops the job if the field no longer holds that
  file, because a newer upload replaced it;
- converts the file through the kernel and writes the Markdown into the long
  text field in the `markdown` text format, replacing what the field held;
- records `converted` with the word count and the number of warnings.

A document that can never convert is recorded as `failed` with a reason an
editor can read, and the job is finished: a PDF with no text layer (it looks
scanned, and text recognition is not available), a document over the size or
page limits, a damaged or password protected file, a kind of file the
converter does not read, or a file that is gone. A timeout, or any other
fault, makes the job fail so that the queue retries it with backoff and
eventually dead letters it ([plugin-queue.md](plugin-queue.md)). A job that
runs twice writes the same text once: nothing is saved when the field already
holds that Markdown.

The write to the long text field saves the item, but the plugin sees the file
has not changed and queues nothing, so there is no loop.

The original file is never changed. The long text field is the only field the
plugin writes. Images in the document are saved by the kernel as files of the
uploader and appear in the Markdown as links, so converting the same document
again saves its images again.

## On the item form

Under each mapped File field the edit form shows the status: queued,
converted with its word count, or failed with the reason. **Convert to
Markdown again** queues the job for the current file. It is on the form of
anyone who can edit the item.

## Converting what is already uploaded

**Convert existing** on a mapping queues a job for every item of the type
whose source field holds a file that is not converted yet, 100 items per
request. Press it again until it says nothing more is waiting. Items already
queued, or already converted into the mapping's current target, are left out so
that repeating the action works through the rest. A failed one is tried again,
so run it once the cause is fixed. Pointing a mapping at another field and
running it converts every file into the new field.

## Notes for site builders

- The `markdown` text format needs the `use markdown` permission to be typed
  by hand, but the plugin writes it as the kernel, so editors need nothing.
- The kernel reports a file whose stored bytes cannot be read as not found,
  so that case is recorded as failed, not retried.
- A bulk "Convert to Markdown" action on the content list is not offered: the
  list's bulk actions are a closed set in the kernel with no plugin seam.

## Under the hood

Two plugin tables: `doc_ingest_mapping` (content type, source field, target
field, enabled) and `doc_ingest_status` (item, source field, file, status,
words, warnings, reason). The queue is `doc_ingest`; a job is
`{item_id, source_field, target_field, file_id}`. The manifest lists
`doc-convert`, `item-api`, `queue`, `db` and `logging`, declares
`item_background` for the worker, and holds `raw_sql` to read content type
field lists and to choose the items "Convert existing" queues.
