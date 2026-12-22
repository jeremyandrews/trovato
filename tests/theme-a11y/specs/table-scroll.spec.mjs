// A table in text scrolls inside its own box (display::format::scroll_tables),
// in every theme: the box takes keyboard focus, is named by the table's
// caption, scrolls sideways with the arrow keys when the table is wider than
// it, and the page itself never scrolls sideways. The benchmark post on the
// kernel site holds one. On Cronaca the table also takes the column's whole
// width while text keeps its measure, and its header row stays in view as
// the box scrolls while a row heading scrolls with its row.
import { expect } from '@playwright/test';
import { reflows } from './checks.mjs';
import { item, open, palettes, test, theme, url, useSettings } from './demo.mjs';

const post = url('kernel', item('kernel', 'Benchmarks: the reclaim change on four workloads'));
const caption = 'The reclaim change on four workloads, median of three runs';

test.beforeAll(async () => {
  await useSettings({ palette: palettes[0] });
});

for (const width of [390, 1440]) {
  test(`table scroll region, ${width}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await open(page, post, '.table-scroll');
    const box = page.locator('.table-scroll').first();
    await expect(box).toHaveAttribute('tabindex', '0');
    await expect(box).toHaveRole('region');
    await expect(box).toHaveAccessibleName(caption);
    await reflows(page);
    if (await box.evaluate((el) => el.scrollWidth > el.clientWidth + 1)) {
      await box.focus();
      await page.keyboard.press('ArrowRight');
      await expect.poll(() => box.evaluate((el) => el.scrollLeft)).toBeGreaterThan(0);
    }
    if (theme === 'cronaca' && width === 1440) {
      const wider = await page.evaluate(() => {
        const content = document.querySelector('.item__content');
        const text = content.querySelector('.table-scroll').parentElement.querySelector('p');
        return document.querySelector('.table-scroll').getBoundingClientRect().width - text.getBoundingClientRect().width;
      });
      expect(wider, 'the table is wider than the text beside it').toBeGreaterThan(16);
    }
  });
}

if (theme === 'cronaca') {
  test('table header stays in view, row headings scroll', async ({ page }) => {
    // A window short enough that the box (70vh) must scroll its table past
    // the caption for the header row to reach the box's top.
    await page.setViewportSize({ width: 1440, height: 150 });
    await open(page, post, '.table-scroll');
    const moved = await page.evaluate(async () => {
      const box = document.querySelector('.table-scroll');
      const top = (selector) => box.querySelector(selector).getBoundingClientRect().top;
      const before = { head: top('thead'), row: top('tbody tr:first-child th') };
      box.scrollTop = box.scrollHeight;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return {
        scrolled: box.scrollTop,
        boxTop: box.getBoundingClientRect().top + box.clientTop,
        head: top('thead'),
        row: before.row - top('tbody tr:first-child th'),
      };
    });
    expect(moved.scrolled, 'the box scrolls').toBeGreaterThan(0);
    expect(Math.abs(moved.head - moved.boxTop), 'the header row at the top of the box').toBeLessThan(1.5);
    expect(Math.abs(moved.row - moved.scrolled), 'the first row heading moved with its row').toBeLessThan(1.5);
  });
}
