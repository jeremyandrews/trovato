## The HTML sanitizer is ammonia 4.2.9 (RUSTSEC-2026-0756)

**Who this affects:** a site where someone you do not fully trust may write in
`full_html`, or in any other text format whose filter is "Trusted HTML". You may
have added such a format, or a Drupal import may have: a Drupal format that did
not limit HTML becomes one. Before the upgrade, deeply nested CSS in a `style`
attribute there made every page showing that text fail. No format with another
filter keeps `style`.

**How to tell:** `/admin/config/formats` lists each format and its
filter. Each has its own permission, `use <format>`. Out of the box only
administrators hold `use full_html`.

**What to do:** nothing beyond the upgrade. Such a page works again, without that
`style`.
