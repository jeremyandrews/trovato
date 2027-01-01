## The HTML sanitizer is ammonia 4.2.9 (RUSTSEC-2026-0756)

**Who this affects:** a site where someone you do not fully trust may write in
`full_html`. Before the upgrade, deeply nested CSS in a `style` attribute there
made every page showing that text fail. Out of the box only administrators hold
`use full_html`; no other text format keeps `style`.

**What to do:** nothing beyond the upgrade. Such a page works again, without that
`style`.
