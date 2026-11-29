trovato.blog's AWS platform is written down as code under `deploy/aws/`:
OpenTofu for one region install in Milan with copies in Frankfurt, Kubernetes
manifests for EKS Auto Mode, and the scripts that put a site on it, deploy it,
roll it back and switch the platform between its launch size and a sleep size
at about half the cost. The design is `docs/design/production-hosting.md`; how
to stand it up from a new AWS account, command by command, is
`deploy/aws/README.md`. Nothing has been applied to a cloud account yet. CI
gains an Infrastructure job: `tofu fmt` and `validate`, tflint, trivy with
every accepted finding named, kubeconform, shellcheck, and two checks that no
workflow holds a static AWS key and that every `FROM` in the Dockerfile names
a digest. The Dockerfile's base images are now pinned by digest, and
`BASE_REGISTRY` builds them from a mirror.

Trovato can now connect to Postgres and Redis over TLS. `sqlx`, `redis` and
`fred` had been built with no TLS support at all, so a server could not
connect to a database that requires it (RDS with `rds.force_ssl`, a managed
Redis with in-transit encryption): `sslmode=verify-full` and `rediss://` URLs
now work, with rustls on `ring`. Plain connections are unchanged.

A server on S3 with no credentials, such as a pod whose Pod Identity
association is missing, now refuses to start, naming the bucket and the fix.
Before, the failed credential lookup was taken for an unreachable store, and
the server started with every upload failing. An S3 error's response body
never reaches a log any more: S3's `SignatureDoesNotMatch` body repeats the
signed request, session token included, and the startup check printed it.
Only S3's error code and message are kept, and any token or signature left in
the text is redacted, including a token an S3-compatible server writes into
its message. The image style service's disk cache helpers, unused
since derivatives moved into the file store, are removed.
