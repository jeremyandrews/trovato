# The batch executor for gathers

BG11 part 15. A signed in user can run a stored gather in the background, a
thousand rows at a time, into a private file, and download it once. The CSV
output (part 16) and the form submissions export (part 18) are built on this;
this part ships the engine and one file format, JSON Lines.

## The API

`POST /api/v1/gather/{query_id}/export` (signed in, `X-CSRF-Token`) answers
`202` with `export_id`, `batch_id` and `download_url`. The gather must be one
the caller may run and one this site serves. A second request while the
caller's last one is queued or running answers `409`; a gather the executor does
not export answers `422` with the reason.

Progress is the existing batch tracker, `GET /api/v1/batch/{batch_id}`:
`progress.processed` is the rows written so far and `progress.total` stays `0`
until the export completes, when it equals the rows written (no count over the
whole result is taken). `POST /api/v1/batch/{batch_id}/cancel` stops the export
at its next job.

`GET /api/v1/gather-export/{id}/download` serves the parts in order, streamed,
with `Cache-Control: no-store, private` and an attachment
`Content-Disposition`. It answers `200` once. The export is the requester's on
the site they asked from, checked in the database; anyone else, an
administrator included, and any other site's host, gets `404`, before and after
the download. `409` while the export is running, `410` once it was downloaded,
expired, failed or cancelled.

## How it runs

An export is one row of `gather_export_job`: the requester, the site, the
gather, a cursor (the last item id read), the number of the next part, the rows
written and skipped, and the parts. The Redis tracker cannot hold a durable
cursor (its record lives 24 hours from its last write), so the row is the truth
and the tracker reports it.

Each queue job (`__kernel_gather_export`, queue `gather_export`) names an export
and a part number. A job:

1. locks the export row; if the export is not running, or the part is not its
   `next_part`, the delivery is a duplicate and nothing is written;
2. stops if the tracker says the batch was cancelled or no longer exists;
3. loads the requester again from the database and reads their permissions
   fresh; a blocked or deleted account, a gather that is gone, or a gather the
   requester may no longer run fails the export;
4. makes the checks a page makes (`GatherService::prepare_export`);
5. reads keyset windows after the cursor until 1,000 rows pass access or the
   source runs out (`GatherService::export_window`); a row access refuses
   counts as skipped;
6. writes one part at a URI keyed by site, export and part number (writing the
   same part twice is harmless), then, in one transaction, appends it, moves the
   cursor, queues the next job or marks the export ready and deletes its own
   queue row.

Memory per job is bounded by a constant: a window of 1,000 rows being read
and up to 1,000 rows already kept. A
job reads at most ten windows: a requester who may see little of a large table
gets short parts (even empty ones) and a cursor that moves on, never one job
that scans the table. The drain arm
(`CronService::drain_gather_export_jobs`) runs jobs on the site they were queued
from, with the same claim, retry and dead letter bookkeeping as the bulk action
queue.

## Access

Item access and field access are decided per row, as the requester, by the same
two pieces the gather page uses: `ViewAccess` (item `view` access with group
facts read once per window) and the field pass `apply_field_filtering`. The
background principal never reads a row on the requester's behalf. The requester's
own unpublished item follows whatever rule the page applies to them.

## What is exported

- Order: the item id ascending (a UUIDv7, so roughly creation order), whatever
  sorts the gather's display declares. A keyset over an arbitrary display sort
  (JSON field values, nulls, joins) is later work.
- Read as Live, in the site's default language, with the stored definition as it
  is: no exposed filter values, contextual values resolved with the requester as
  the current user. A definition with includes is refused. A field
  named like an item column (`id`, `author_id`) shows its own value; the
  cursor and the access check read the item's.
  An export reads Live whatever the definition says about stages.
- Refused with a `422`: a definition over a table other than `item`, a record
  type, an entity table or a plugin's own table; one with aggregation (group by,
  distinct); one that joins other tables (a join can repeat an item, which a
  keyset cannot page); a network wide one; one that needs the item of a page.
- A row is what the gather's projection selects, one JSON object per line.

## Files, expiry and the sweep

Parts are private files under `data-export/gather/{site}/{export}/` in the file
store. The `/files/` route refuses anything under `data-export/`, so a part has
no public address. When the last part has been sent the export is marked
downloaded and its parts are deleted; a download that fails part way, or whose client goes away, gives the
download back (an export cancelled while its last job ran is not handed over). A started download blocks another for an hour. Exports nobody
downloaded expire 24 hours after they finish; the cron pass
(`CronService::sweep_gather_exports`) deletes the parts of expired, downloaded,
failed and cancelled exports, fifty a pass, and the rows a week later.

## The encoder

`PartEncoder` (`batch/gather_export.rs`) writes the rows of one part as bytes
and names the file's extension and content type; `JsonLines` is the one
implementation. A second format is another implementation, chosen where
`GatherExportExecutor::encoder` is, with no change to the executor's steps.
Concatenating the parts must give a complete file, so a format with a header
writes it in part 0 only.
