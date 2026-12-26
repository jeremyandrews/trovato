# Editor.js, vendored

The block editor's scripts (the `block_editor` library in
`crates/kernel/src/form/assets.rs`). They are served from the site itself, so
the security policy names no CDN. Each file is the package's `dist/*.umd.js`
exactly as npm publishes it. Its `sha384` hash is the integrity value in
`assets.rs`, and a unit test there checks that the two still match.

To upgrade one, download the new `dist/*.umd.js`, name it `<package>-<version>.umd.js`,
update its row here and its path and hash in `assets.rs`, and delete the old file.

| File | Package | Version | Licence | Licence text |
|---|---|---|---|---|
| `editorjs-2.31.5.umd.js` | `@editorjs/editorjs` | 2.31.5 | Apache-2.0 | `LICENSE-editorjs.txt` |
| `header-2.8.8.umd.js` | `@editorjs/header` | 2.8.8 | MIT | `LICENSE-header.txt` |
| `list-1.9.0.umd.js` | `@editorjs/list` | 1.9.0 | MIT | `LICENSE-list.txt` |
| `quote-2.7.6.umd.js` | `@editorjs/quote` | 2.7.6 | MIT | `LICENSE-quote.txt` |
| `code-2.9.4.umd.js` | `@editorjs/code` | 2.9.4 | MIT | `LICENSE-code.txt` |
| `image-2.10.3.umd.js` | `@editorjs/image` | 2.10.3 | MIT | `LICENSE-image.txt` |
| `delimiter-1.4.2.umd.js` | `@editorjs/delimiter` | 1.4.2 | MIT | `LICENSE-delimiter.txt` |
| `embed-2.8.0.umd.js` | `@editorjs/embed` | 2.8.0 | MIT | `LICENSE-embed.txt` (the npm package ships none; this is the repository's `LICENSE.md`) |

Upstream: https://github.com/codex-team/editor.js and https://github.com/editor-js.
