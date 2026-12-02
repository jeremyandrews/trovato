Docker Publish keeps its BuildKit layer cache in GHCR now, in the
`trovato-buildcache` package under the tags `buildcache-amd64` and
`buildcache-arm64`, instead of in the GitHub Actions cache. Its
`type=gha,mode=max` export, one per platform, took about 5.46 GB of the
repository's 10 GB Actions cache, which CI's Rust caches share, so the Rust
caches main saved were evicted and Test shards started cold. The registry cache
keeps `mode=max`, and a new check, `scripts/ci-check-no-gha-cache-to.sh`, run
by `scripts/ci-scripts-test.sh`, fails any workflow that exports a `cache-to`
of `type=gha`. Its one named exception is the Cluster job's single platform
`cluster-cook` cache, allowed in `ci.yml` alone and named in the check's
output whenever it passes.
