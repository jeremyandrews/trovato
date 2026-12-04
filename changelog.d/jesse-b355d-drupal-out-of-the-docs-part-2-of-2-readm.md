The documents outside `docs/design/`, the interface strings and the admin
templates described Trovato through Drupal. A word swap (Views to Gather, node
to item, hook to tap, module to plugin) had been run over sentences about Drupal
itself, so they credited Drupal with Trovato's names. They now say what Trovato
does in its own terms. The comparison with Drupal 6 is gone, including the
mapping document, and the gap, roadmap and design choice documents state what
Trovato has, lacks or chose. The gather builder's page counting option reads
"Count ?page= from 0 (keeps older links working)". A guard,
`scripts/docs-no-drupal-check.sh`, runs in the local gate and in the CI script
tests, and fails on any mention of Drupal in those paths except the lines that
name it as a source system the importer reads.
