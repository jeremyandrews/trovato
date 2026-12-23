The pixel work of an image derivative: decoding an original upright,
the resize effects, and encoding the result as JPEG, AVIF, WebP or PNG.

It is its own crate so the dev and test profiles can optimize it
(`[profile.dev.package.trovato-image-pipeline]` in the workspace
`Cargo.toml`). The `image` crate's encoders are generic over their writer and
are compiled where they are named: written in the kernel, an AVIF derivative
was encoded by unoptimized code in every debug build, about fifteen times
slower than a release build, long enough for a page of pictures to time out in
the browser checks. Named here, they are compiled here.
