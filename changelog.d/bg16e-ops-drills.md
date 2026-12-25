Production on AWS practises its failures: `deploy/aws/scripts/failover-drill.sh`
fails the database, the cache, a zone, a pod and a node on purpose under load, and
compares each outage with a budget.
`deploy/aws/scripts/restore-drill.sh` restores the database and its files into a
throwaway copy, tests it and measures the time.
Both drills run monthly in the cluster (`setup-drills.sh`, `run-drill.sh`). One
that fails while it runs is a morning mail, never a page; one that never starts
sends nothing yet.
New restore runbook: `docs/deployment/restore-runbook.md`.
Deploys and rollbacks on AWS take the old servers away zone by zone.
Mail in `deploy/aws` goes through Postmark by default; SES is off unless
`ses_enabled` is set, and the next apply removes it once the SMTP user's keys are
deleted (README, Mail over SES).
Two of the three zones on AWS now carry the whole launch load: four servers at
most, and a lost zone's servers move after a minute.
Redis connections, sessions included, now have a maximum lifetime and an idle
timeout, and one whose server was demoted to a replica is replaced.
