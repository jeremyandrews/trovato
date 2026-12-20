// The lead story's layout, for a theme the kernel draws one for
// (docs/design/themes.md, "Part (i), first half"): a lead with no stories
// after it keeps the whole row, and with list images off its words take
// the whole lead while no list shows a photo, wherever the list is drawn.
import { expect } from '@playwright/test';
import { drawsLead, open, pages, palettes, test, useSettings } from './demo.mjs';

const [, front, shows] = pages.find(([name]) => name === 'front');

// How far `inner` falls short of `outer`'s content box, in pixels.
const shortfall = (page, outer, inner) =>
  page.evaluate(([outer, inner]) => {
    const box = document.querySelector(outer);
    const style = getComputedStyle(box);
    const content = box.getBoundingClientRect().width
      - parseFloat(style.paddingInlineStart) - parseFloat(style.paddingInlineEnd);
    return content - document.querySelector(inner).getBoundingClientRect().width;
  }, [outer, inner]);

if (drawsLead) {
  test.describe('the lead', () => {
    test.beforeAll(async () => {
      await useSettings({ palette: palettes[0] });
    });

    test('alone, it keeps the whole row, 1440', async ({ page }) => {
      await page.setViewportSize({ width: 1440, height: 900 });
      await open(page, front, shows);
      await page.locator('.lead-stories__more').evaluate((more) => more.remove());
      expect(await shortfall(page, '.lead-stories', '.lead-stories__lead')).toBeLessThan(1);
    });

    test.describe('with list images off', () => {
      test.beforeAll(async () => {
        await useSettings({ palette: palettes[0], featured_images: 'off' });
      });
      test.afterAll(async () => {
        await useSettings({ palette: palettes[0] });
      });

      for (const width of [390, 1440]) {
        test(`its words take the whole lead, ${width}`, async ({ page }) => {
          await page.setViewportSize({ width, height: 900 });
          await open(page, front, shows);
          const lens = '.lead-stories__lead .lens--summary';
          expect(await shortfall(page, lens, `${lens} .lens__title`)).toBeLessThan(1);
        });

        test(`no list shows a photo, wherever it is drawn, ${width}`, async ({ page }) => {
          await page.setViewportSize({ width, height: 900 });
          await open(page, front, shows);
          // A list outside the front page (a gather's) has no front page
          // wrapper around it.
          await page.locator('.front-listing').evaluate((wrapper) => wrapper.replaceWith(...wrapper.childNodes));
          const shown = await page.locator(':is(.lead-stories, .post-list) img').evaluateAll((images) =>
            images.filter((img) => img.checkVisibility()).map((img) => img.src));
          expect(shown).toEqual([]);
        });
      }
    });
  });
}
