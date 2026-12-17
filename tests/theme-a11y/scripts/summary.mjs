// The run's tables as Markdown: each check by palette (or swept option),
// mode and width, axe by page, then the performance measurements. The job
// appends them to its step summary.
import { existsSync, readFileSync } from 'node:fs';

const rows = (file) =>
  existsSync(`test-results/${file}`)
    ? readFileSync(`test-results/${file}`, 'utf8').trim().split('\n').map((l) => JSON.parse(l))
    : [];
const kb = (n) => (n / 1000).toFixed(1);

// Every test the report holds, with the view it was marked with, if any.
const report = existsSync('test-results/results.json')
  ? JSON.parse(readFileSync('test-results/results.json', 'utf8'))
  : { suites: [] };
const tests = (suite) => [
  ...(suite.specs ?? []).flatMap((spec) => spec.tests),
  ...(suite.suites ?? []).flatMap(tests),
];
const views = new Map();
for (const t of report.suites.flatMap(tests)) {
  const marks = [...t.annotations, ...t.results.flatMap((r) => r.annotations ?? [])];
  const view = marks.find((a) => a.type === 'view');
  if (!view) continue;
  const r = JSON.parse(view.description);
  const key = [r.check, r.option ?? r.palette, r.scheme ?? '', r.width].join(' | ');
  const [passed, total] = views.get(key) ?? [0, 0];
  views.set(key, [passed + (t.status === 'expected'), total + 1]);
}
console.log('| Check | Palette or option | Mode | Width | Pages passed | Result |\n|---|---|---|---|---|---|');
for (const [key, [passed, total]] of views) {
  console.log(`| ${key} | ${passed} of ${total} | ${passed === total ? 'pass' : 'fail'} |`);
}
console.log('\n| Palette | Mode | Width | Page | Violations | Incomplete |\n|---|---|---|---|---|---|');
for (const r of rows('axe.jsonl').filter((r) => r.check === 'axe')) {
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
