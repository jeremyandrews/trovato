The resident queue runner is set from the admin now, on **Reports > Cron**
(`/admin/reports/cron`), or with `trovato queue-runner enable
[--poll-interval-secs N]`, `disable` and `show` for a scripted setup. Before
this the only way to turn it on was an `INSERT INTO site_config` that
`docs/plugin-queue.md` printed for operators to run by hand. Both paths save
through one function, which refuses a cycle outside 1 to 3600 seconds, and
both write the same site log entry. The setting stays out of `config export`,
as before: whether a deployment runs a runner belongs to that deployment.

Switching the runner on used to make every server's cron stop draining the
queue at once, while the runner itself only starts when a server starts, so
from the save to the next restart nobody drained it. Cron now steps aside only
when a runner is running in its own process, and the cron report says when
the setting is on but this server has not picked it up yet.
