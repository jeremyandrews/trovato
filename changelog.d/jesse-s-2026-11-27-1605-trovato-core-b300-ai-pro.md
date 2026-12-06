Pressing Test on a provider at `/admin/system/ai-providers` could show
"Latency: undefinedms" instead of the connection test's real result.

The root cause: browser scripts posted multipart bodies to urlencoded `Form`
handlers, and the rejection bypassed the handler's JSON contract. The Test
route's `Form` extractor refuses anything but a urlencoded body, before the
handler runs and with a plain text body, so the script read `latency_ms` as
undefined.

The route now takes `Form` by hand: a body it refuses answers in the usual
`{success, message, latency_ms}` JSON, with the rejection's own status and a
`code` the script shows through the page's translated words. Every answer also
carries a fresh `csrf_token`, which the script puts back in the form, so a
second press on one page load no longer meets a spent token. The script shows
a latency only when `latency_ms` is a number.
