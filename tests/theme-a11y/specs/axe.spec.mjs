// Every palette, light and dark, phone and desktop, every page: axe with the
// WCAG 2.2 A and AA tags finds nothing, and the page asks no other host for
// anything. Incomplete results (what axe could not decide) are recorded for
// the run's summary, not failed. The front page and the thread are kept as
// screenshots.
import { expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { join } from 'node:path';
import { eachView, record, results, theme } from './demo.mjs';

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];
const SHOTS = ['front', 'thread'];

// The violations axe finds on the opened page, its incomplete results kept
// in axe.jsonl beside `view`.
export async function axeViolations(page, view) {
  const axe = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  record('axe.jsonl', { ...view, violations: axe.violations.length, incomplete: axe.incomplete.map((r) => r.id) });
  return axe.violations.map((v) => ({ id: v.id, nodes: v.nodes.map((n) => n.target.join(' ')) }));
}

eachView(async (page, view) => {
  const violations = await axeViolations(page, view);
  if (SHOTS.includes(view.page)) {
    await page.screenshot({
      path: join(results, 'screenshots', `${theme}-${view.palette}-${view.scheme}-${view.width}-${view.page}.png`),
      fullPage: true,
    });
  }
  expect(violations).toEqual([]);
}, 'axe');
