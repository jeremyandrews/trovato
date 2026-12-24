Production on AWS practises its failures. `deploy/aws/scripts/failover-drill.sh`
fails the database, the cache, a zone, a pod and a node on purpose under load and
compares the outage with a budget; `restore-drill.sh` restores the database and
its files into a throwaway copy, tests it and measures the time. Both run monthly,
and a failed drill is a morning mail.
Mail in `deploy/aws` goes through Postmark by default; SES is off unless
`ses_enabled` is set.
Redis connections, sessions included, now have a maximum lifetime and an idle
timeout, and one whose server was demoted to a replica is replaced.
