// Every palette, light and dark, phone and desktop, every page: axe with the
// WCAG 2.2 A and AA tags finds nothing, and the page asks no other host for
// anything. Incomplete results (what axe could not decide) are recorded for
// the run's summary, not failed. The front page and the thread are kept as
// screenshots.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { join } from 'node:path';
import { offOrigin, open, pages, palettes, record, results, theme, useSettings } from './demo.mjs';

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];
const SHOTS = ['front', 'thread'];

for (const palette of palettes) {
  test.describe(palette, () => {
    test.beforeAll(async () => {
      await useSettings({ palette });
    });

    for (const scheme of ['light', 'dark']) {
      for (const width of [390, 1440]) {
        for (const [name, address, shows] of pages) {
          test(`${name}, ${scheme}, ${width}`, async ({ page }) => {
            await page.emulateMedia({ colorScheme: scheme });
            await page.setViewportSize({ width, height: 900 });
            const elsewhere = offOrigin(page, address);
            await open(page, address, shows);
            const axe = await new AxeBuilder({ page }).withTags(TAGS).analyze();
            record('axe.jsonl', {
              palette,
              scheme,
              width,
              page: name,
              violations: axe.violations.length,
              incomplete: axe.incomplete.map((r) => r.id),
            });
            if (SHOTS.includes(name)) {
              await page.screenshot({
                path: join(results, 'screenshots', `${theme}-${palette}-${scheme}-${width}-${name}.png`),
                fullPage: true,
              });
            }
            expect(elsewhere, 'requests to another host').toEqual([]);
            expect(
              axe.violations.map((v) => ({ id: v.id, nodes: v.nodes.map((n) => n.target.join(' ')) })),
            ).toEqual([]);
          });
        }
      }
    }
  });
}
