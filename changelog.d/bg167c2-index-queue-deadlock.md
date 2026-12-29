Cron on an install in `host` mode empties the static index's queue without waiting for rows another transaction is writing, so it no longer deadlocks with the delete of a site's items.
