Three release hygiene fixes. First, comments and docs that say which release
added part of the plugin contract now name the release it shipped in, in one
form, "Added by B273 in 0.106.0". The old form, "after X.Y.Z", was filled in
from `Cargo.toml`, which names the next release, so 21 lines in the WIT file,
the SDK and the plugin guide said "after 0.106.0" for things that shipped in
0.106.0, and six more said "after 0.105.0" for B80 and B92, which shipped in
0.105.0 (one of them wrapped across two lines). Every such line was checked
against the release tags and rewritten, and `scripts/provenance-check.sh` now
fails a mention, wrapped or not, that names a release past `Cargo.toml`'s, an
untagged older one, or "after" a release that has not been tagged, in CI's
Version Step job and in `scripts/pre-commit-check.sh`.

Second, `scripts/semver-check.sh` is the one SDK semver command. The command
`docs/RELEASING.md` gave could not run, because it looked for a baseline on
crates.io, where `trovato-sdk` is not published; CI's `SDK Semver Gate` job
now calls the same script, with the newest reachable `v*` tag as the baseline,
both SDK crates and the pinned nightly toolchain.

Third, a Docker image built from `main` after a release is now a prerelease of
the next patch, `0.106.1-nightly.<commits since v0.106.0>`, instead of the plain
`0.106.<patch + commits>` it used to publish, which looked like a patch release
and sorted above the real one. `scripts/image-version.sh` computes the number
and `scripts/release-scripts-test.sh` tests it.
