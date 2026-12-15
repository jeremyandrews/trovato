// The run's tables as Markdown: axe by palette, mode, width and page, then
// the performance measurements. The job appends them to its step summary.
import { existsSync, readFileSync } from 'node:fs';

const rows = (file) =>
  existsSync(`test-results/${file}`)
    ? readFileSync(`test-results/${file}`, 'utf8').trim().split('\n').map((l) => JSON.parse(l))
    : [];
const kb = (n) => (n / 1000).toFixed(1);

console.log('| Palette | Mode | Width | Page | Violations | Incomplete |\n|---|---|---|---|---|---|');
for (const r of rows('axe.jsonl')) {
  console.log(`| ${r.palette} | ${r.scheme} | ${r.width} | ${r.page} | ${r.violations} | ${r.incomplete.join(', ') || 0} |`);
}
console.log('\n| Page | File | Raw KB | Gzip KB |\n|---|---|---|---|');
for (const r of rows('performance.jsonl')) {
  for (const f of [...(r.sheets ?? []), ...(r.fonts ?? []), ...(r.files ?? [])]) {
    console.log(`| ${r.page} | ${new URL(f.url).pathname} | ${kb(f.raw)} | ${kb(f.gzip)} |`);
  }
  if (r.shift !== undefined) console.log(`| ${r.page} | layout shift | ${r.shift.toFixed(4)} | |`);
  if (r.total !== undefined) console.log(`| ${r.page} | HTML and stylesheets | | ${kb(r.total)} |`);
}
