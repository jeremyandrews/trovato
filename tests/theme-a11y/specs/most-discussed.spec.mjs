// The week's most discussed posts, for a theme whose front page signature
// they are (docs/design/themes.md, "Cronaca: technical news"): beside the
// list at the inline end from 60rem, at the inline start with the sidebar
// on the left, after the list below 60rem (at 900px as on a phone), and
// gone with the sidebar off.
import { expect } from '@playwright/test';
import { open, pages, palettes, signature, test, useSettings } from './demo.mjs';

const [, front, shows] = pages.find(([name]) => name === 'front');

// Where the aside sits against the list, or null when the page has none.
const place = (page) =>
  page.evaluate(() => {
    const aside = document.querySelector('.most-discussed')?.getBoundingClientRect();
    const list = document.querySelector('.post-list').getBoundingClientRect();
    if (!aside) return null;
    if (aside.top >= list.bottom) return 'after';
    if (aside.left >= list.right) return 'end';
    if (aside.right <= list.left) return 'start';
    return 'over';
  });

if (signature === 'most_discussed') {
  for (const [sidebar, sizes] of [
    ['right', [[1440, 'end'], [900, 'after'], [390, 'after']]],
    ['left', [[1440, 'start'], [900, 'after'], [390, 'after']]],
    ['none', [[1440, null], [390, null]]],
  ]) {
    test.describe(`most discussed, sidebar ${sidebar}`, () => {
      test.beforeAll(async () => {
        await useSettings({ palette: palettes[0], sidebar });
      });

      for (const [width, where] of sizes) {
        test(`${width}`, async ({ page }) => {
          await page.setViewportSize({ width, height: 900 });
          await open(page, front, shows);
          expect(await place(page)).toBe(where);
        });
      }

      if (sidebar === 'none') {
        test('both sidebars follow the text, 1440', async ({ page }) => {
          await page.setViewportSize({ width: 1440, height: 900 });
          await open(page, front, shows);
          const [text, first, second] = await page.evaluate(() => {
            const first = document.querySelector('.region--sidebar');
            const second = first.cloneNode(true);
            second.classList.replace('region--sidebar', 'region--sidebar_second');
            first.after(second);
            return [document.querySelector('.page-layout__main'), first, second].map((el) => el.getBoundingClientRect().toJSON());
          });
          expect(first.top).toBeGreaterThanOrEqual(text.bottom);
          expect(second.top).toBeGreaterThanOrEqual(first.bottom);
          expect(second.width).toBe(text.width);
        });
      }
    });
  }
}
