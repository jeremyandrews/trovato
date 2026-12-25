# Kubernetes schemas

The JSON schemas `scripts/kubeconform.sh` checks this repository's Kubernetes
manifests against, so the check needs no network. Each file is copied unchanged
from one commit of the repository kubeconform reads by default:

- Source: https://github.com/yannh/kubernetes-json-schema, at the commit named
  in `COMMIT`, under the same paths.
- Set: `master-standalone-strict`, the one kubeconform uses with `-strict` and
  no `-kubernetes-version`. `master` is the Kubernetes development branch as it
  was at that commit.
- Licence: Apache License 2.0, `LICENSE` here, copied from the source. The
  schemas are generated from the API definition of Kubernetes, which has the
  same licence.
- `SHA256SUMS`: the SHA-256 of each file, compared at every check.

Never edit these files by hand: `scripts/refresh-kubernetes-schemas.sh` adds a
schema or moves the commit. How is in
[docs/testing-ci.md](../../docs/testing-ci.md#kubernetes-schemas).
