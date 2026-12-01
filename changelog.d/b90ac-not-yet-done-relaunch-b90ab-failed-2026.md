The Redis v1 queue is removed. Every cron run popped two Redis lists,
`email:send` and `search:reindex`, that nothing had written since mail moved
to the outbox, so the code kept a second, lossy queue alive with no producer.
The `Queue` trait, `RedisQueue`, the `process_queues` cron task and its
legacy mail and reindex handlers are gone; background jobs live in
`plugin_queue` and mail in `mail_outbox`, and every other use of Redis
(sessions, rate limits, the cache, cron locks) is unchanged. The keys
`queue:email:send` and `queue:search:reindex` are no longer read and may be
deleted (`UPGRADING.md`).

**API change:** `/cron/status` no longer has `queue_lengths`, the lengths of
two lists nothing filled. It reports `plugin_queue` (ready, claimed, dead) and
`mail_outbox` (queued, sending, sent, failed, suppressed, cancelled), each from
one grouped query, under the same `administer site` permission.
