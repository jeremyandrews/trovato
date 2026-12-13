A signed in user can now ask the kernel to run a stored `item` gather in the
background and download the result as a file.

`POST /api/v1/gather/{query_id}/export` queues the run and answers 202 with an
export id and a batch id; `GET /api/v1/batch/{batch_id}` reports the rows
written so far, and `GET /api/v1/gather-export/{id}/download` serves the
finished file, once, to the user who asked and on the blog they asked from.
The gather is read in keyset windows of at most 1,000 rows, each its own queue
job, ordered by item id and never by `OFFSET`, so an export costs the same at
its millionth row as at its first and holds at most a thousand rows in memory.
Every row is checked for item access and field access as the requester, read
fresh before each job, so a blocked or deleted account fails the export and a
row the page would not show is not in the file. The parts are private files
under `data-export/gather/`, out of reach of `/files/`, and are deleted when the
file has been downloaded or 24 hours after the export finished. A user has one
export running per blog at a time (409 for a second); a gather that groups,
joins, reads another table than `item` or is network wide is refused with a 422.
This is the engine the CSV export and the form submissions export are built
on; the file is JSON Lines in this release.
