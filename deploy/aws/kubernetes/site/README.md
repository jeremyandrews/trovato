# One site's manifests (templates)

`deploy/aws/scripts/render-site.sh <site> <image>` fills these from
`tofu output` and writes them to `deploy/aws/sites/<site>/`, which is
committed: the rendered files hold names, addresses and digests, never a
secret. `add-site.sh` applies them the first time, `deploy.sh` and
`rollback.sh` after that. `${NAME}` is replaced; nothing else is.

`mail-job.yaml` and `migrate-job.yaml` are rendered as `.template` files: they
are Jobs, which `mail-setup.sh` and `deploy.sh` start with a name of their own.
Lines between `# @if ses` or `# @if postmark` and `# @end` are kept only for a
site that mails that way. The monthly drills' manifests are in
`../drills/`, filled and applied by `setup-drills.sh`.
