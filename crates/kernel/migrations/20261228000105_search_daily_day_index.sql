-- no-transaction
-- Hosted tenancy part 6: the nightly prune deletes `search_daily` rows by day
-- across every blog, and the per blog key leads with the blog. Built
-- concurrently; a failed build leaves an INVALID index under this name:
-- DROP INDEX CONCURRENTLY search_daily_day_idx, then rerun.
CREATE INDEX CONCURRENTLY search_daily_day_idx ON search_daily (day);
