### Changed

- The kernel has one HTML sanitizer. Every ammonia allowlist it cleaned with
  (the text formats, the page builder, the Markdown filter, the block editor,
  block rendering) is now a named policy on `FilterPipeline`
  (`FilterPipeline::sanitize(Policy::…, html)`), and the two tag strippers are
  one `content::strip_html`. No caller's allowed tags or attributes changed; a
  test checks each against the list recorded before the change
  (`crates/kernel/src/content/sanitizer_policies.txt`).

### Security

- `responsive_image` no longer lets its `alt` end the attribute. The alt went
  through ammonia's markup cleaner, which writes `"` as it is, so an alt with a
  quote in it could add an attribute of its own to the `<img>`. The alt is now
  reduced to text and escaped for the attribute, and so are the URL, `loading`
  and the widths.
