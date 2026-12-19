// Bolina's log rows (themes/bolina/static/css/bolina.css): a row with no
// photograph has no thumbnail track, so its title takes the width; a
// title drawn as linked text stays as the row's link; and a summary in any
// other listing keeps every field its lens draws.
import { expect } from '@playwright/test';
import { open, pages, palettes, test, theme, useSettings } from './demo.mjs';

if (theme === 'bolina') {
  const [, front, shows] = pages.find(([name]) => name === 'front');

  test.describe('log rows', () => {
    test.beforeAll(async () => {
      await useSettings({ palette: palettes[0] });
    });

    for (const width of [390, 1440]) {
      test(`a row without a photograph has no thumbnail track at ${width}`, async ({ page }) => {
        await page.setViewportSize({ width, height: 900 });
        await open(page, front, shows);
        const row = page.locator('.post-list--log .log-entry:has(> .field--look-image)').first();
        await expect(row).toBeVisible();
        const geometry = await row.evaluate((original) => {
          const bare = original.cloneNode(true);
          bare.querySelector(':scope > .field--look-image').remove();
          original.after(bare);
          const areas = (el) => getComputedStyle(el).gridTemplateAreas;
          const title = bare.querySelector(':scope > .field--look-title').getBoundingClientRect();
          const box = bare.getBoundingClientRect();
          const data = bare.querySelector('.log-entry__data').getBoundingClientRect();
          return {
            withPhoto: areas(original),
            without: areas(bare),
            titleEnd: title.right,
            rowEnd: box.right - parseFloat(getComputedStyle(bare).paddingRight),
            dataToTitle: title.top - data.bottom,
            gap: parseFloat(getComputedStyle(bare).rowGap),
          };
        });
        expect(geometry.withPhoto).toContain('thumb');
        expect(geometry.without).not.toContain('thumb');
        if (width >= 640) {
          expect(geometry.rowEnd - geometry.titleEnd).toBeLessThan(1);
        } else {
          expect(geometry.dataToTitle).toBeLessThanOrEqual(geometry.gap + 1);
        }
      });
    }

    test('a title drawn as linked text stays the row link', async ({ page }) => {
      await open(page, front, shows);
      const row = page.locator('.post-list--log .log-entry').first();
      await row.evaluate((original) => {
        const linked = original.cloneNode(true);
        linked.querySelector(':scope > .field--look-title').outerHTML =
          '<div class="field field--look-text_linked"><a href="/" id="linked-title">Linked title</a></div>';
        original.after(linked);
      });
      await expect(page.locator('#linked-title')).toBeVisible();
    });

    test('a summary outside the log keeps every field it draws', async ({ page }) => {
      await open(page, front, shows);
      await page.locator('main').evaluate((main) => {
        main.insertAdjacentHTML(
          'beforeend',
          '<article class="lens lens--summary log-entry" id="elsewhere">' +
            '<div class="field field--look-text_plain">A teaser</div>' +
            '<div class="field field--look-read_more"><a href="/">Read more</a></div>' +
            '</article>',
        );
      });
      await expect(page.locator('#elsewhere .field--look-text_plain')).toBeVisible();
      await expect(page.locator('#elsewhere .field--look-read_more a')).toBeVisible();
    });
  });
}
