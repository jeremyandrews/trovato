// B478i: a spread, a look and a lens layout a plugin adds, drawn on a real
// site. Not part of `npm test`; run by hand against a site seeded with
// scripts/seed-site.sh, with trovato_display_example installed and
// fixtures/b478i/ imported (`trovato config import fixtures/b478i/config`,
// `trovato import fixtures/b478i/people.ndjson --in-process`):
//
//   ADMIN_A11Y_BASE=http://localhost:3478 node b478i-display.mjs
//
// It takes the screenshots into docs/screenshots/ as an anonymous visitor:
// the photo stories through the example plugin's `ribbon` spread at 1440 and
// 390 pixels wide, and the team through the `card` preset, whose `initials`
// look draws in the `badge` layout. It runs axe (WCAG 2.2 A and AA) on each
// page and fails on any violation.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3478';
const OUT = process.env.B478I_OUT || fileURLToPath(new URL('../../docs/screenshots/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
fs.mkdirSync(OUT, { recursive: true });

const failures = [];

async function axe(page, label) {
  const results = await new AxeBuilder({ page }).include('.gather-query').withTags(TAGS).analyze();
  for (const v of results.violations) {
    failures.push(`${label}: ${v.id} (${v.nodes.length}) ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  console.log(`axe ${label}: ${results.violations.length} violations`);
}

const browser = await chromium.launch();
try {
  for (const width of [1440, 390]) {
    const context = await browser.newContext({ viewport: { width, height: 900 } });
    const page = await context.newPage();
    for (const [path, name] of [
      ['/gather/stories_ribbon', `b478i-ribbon-${width}`],
      ['/gather/people_ribbon', `b478i-initials-card-${width}`],
    ]) {
      await page.goto(`${BASE}${path}`, { waitUntil: 'networkidle' });
      await axe(page, name);
      const file = `${OUT}${name}.png`;
      await page.locator('.gather-query').first().screenshot({ path: file });
      console.log(`wrote ${file}`);
    }
    await context.close();
  }
} finally {
  await browser.close();
}
if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
