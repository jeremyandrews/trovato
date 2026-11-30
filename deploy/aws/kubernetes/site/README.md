# One site's manifests (templates)

`deploy/aws/scripts/render-site.sh <site> <image>` fills these from
`tofu output` and writes them to `deploy/aws/sites/<site>/`, which is
committed: the rendered files hold names, addresses and digests, never a
secret. `add-site.sh` applies them the first time, `deploy.sh` and
`rollback.sh` after that. `${NAME}` is replaced; nothing else is.
