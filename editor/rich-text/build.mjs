// Build the rich text editor into the kernel's static directory.
//
//   npm ci && npm run build
//
// One script and one stylesheet, served from /static like every other kernel
// asset (script-src 'self' needs nothing else). The output is committed, so a
// server needs no Node; CI rebuilds it and fails if the committed copy
// differs from the source.
import { build } from "esbuild";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "../..");

await build({
  entryPoints: { "js/rich-text-editor": "src/main.ts", "css/rich-text-editor": "src/rich-text-editor.css" },
  bundle: true,
  minify: true,
  format: "iife",
  target: ["es2020"],
  legalComments: "eof",
  outdir: join(root, "static"),
  logLevel: "info",
});
