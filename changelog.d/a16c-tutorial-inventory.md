The repository no longer carries a compiled plugin or a copy of Ritrovo's
configuration. `plugins/ritrovo_importer/ritrovo_importer.wasm` was a module
built in another repository and committed here so one test could load it, and
`docs/tutorial/config/` was a copy of Ritrovo's configuration set that had
drifted from Ritrovo's own `demo/config/` since the set moved there in September
(different roles, gathers, tiles, menu links and conference fields). The image
copied that directory into `/app/docs/tutorial/config/`, where nothing read it:
Ritrovo's demo imports its own set. Both are gone, and so is the `Dockerfile`
line.

`ritrovo_paired_consumer_test.rs` still drives the unmodified Ritrovo importer
through the plugin queue. `scripts/ci-build-plugins.sh`, which every CI job
already runs, now builds it from Ritrovo commit `8e72d37` with a lockfile kept
beside the test, because Ritrovo commits none. The script writes a `BUILT_FROM`
file naming the commit and the sha256 of what it built, and the test checks
both in place of the old committed sha256, which no rebuild can reproduce: the
module embeds the builder's cargo paths.

`docs/tutorial/FEATURE-MAP.md` and `docs/tutorial/OUTLINE.md` are new: every
kernel feature with the tutorial part that teaches it or the reason none does,
and the plan for rewriting the tutorial against the kernel image Ritrovo pins.
