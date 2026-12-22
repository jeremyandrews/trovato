// A venue's front page (docs/design/themes.md, "Locanda"), on the farm stay
// demo, in English and Italian, at 320, 390 and 1440, scripts on and off,
// with the theme's defaults set here: it is in the page's language, it
// opens with the photo and the name readable below it, the book action is in
// view without scrolling, the map links are there, nothing runs past the
// screen's edge, the phone's quick actions bar never covers the footer, and,
// with scripts on, axe finds nothing in either scheme (the Italian page is checked only here,
// which keeps the job short).
import { expect } from '@playwright/test';
import { axeViolations, keepsTextSpacing } from './checks.mjs';
import { demoSite, lineage, open, palettes, shoot, test, url, useSettings, viewed } from './demo.mjs';

// These checks read Locanda's own markup (`.locanda-hours`, `.locanda-bar`),
// so they run for Locanda or a child of it on the farm stay, not for any
// theme that happens to be drawn for that site.
const venue = demoSite;
const languages = lineage.includes('locanda') && venue === 'venue' ? [['en', '/'], ['it', '/it']] : [];
// What the hours block is called in each language: proof the page was served
// in it, not only addressed so.
const hours = { en: 'Opening hours', it: 'Orari di apertura' };

for (const [language, path] of languages) {
  for (const scripts of [true, false]) {
    test.describe(`venue front page, ${language}, scripts ${scripts ? 'on' : 'off'}`, () => {
      test.use({ javaScriptEnabled: scripts });
      test.beforeAll(async () => {
        await useSettings({ palette: palettes[0] });
      });

      for (const width of [320, 390, 1440]) {
        test(`${width}`, async ({ page }) => {
          await page.setViewportSize({ width, height: 844 });
          await open(page, url(venue, path), 'h1');
          await expect(page.locator('html')).toHaveAttribute('lang', language);
          await expect(page.locator('.locanda-hours h2').first()).toHaveText(hours[language]);
          for (const tile of ['.tile--venue_prices', '.tile--venue_gallery']) {
            await expect(page.locator(tile), `${tile} on the front page`).toHaveCount(1);
          }

          const photo = page.locator('.locanda-hero__photo');
          await expect(photo).toBeVisible();
          await expect.poll(() => photo.evaluate((img) => img.complete && img.naturalWidth > 0)).toBe(true);
          await expect(page.locator('h1')).toBeInViewport();

          const book = page.locator(width < 768 ? '.locanda-bar__book' : '.site-header .locanda-book');
          await expect(book).toBeInViewport({ ratio: 1 });
          await expect(page.locator('a[href^="https://maps.apple.com/?daddr="]').first()).toBeAttached();
          await expect(page.locator('a[href^="https://www.openstreetmap.org/search?query="]').first()).toBeAttached();

          const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
          expect(overflow, 'nothing runs past the edge').toBeLessThanOrEqual(0);

          await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
          const below = await page.evaluate(() => {
            const bar = document.querySelector('.locanda-bar');
            if (!bar?.checkVisibility()) return -Infinity;
            const bottoms = [...document.querySelectorAll('.footer :is(p, a, div, section, fieldset)')]
              .filter((el) => el.checkVisibility() && !bar.contains(el))
              .map((el) => el.getBoundingClientRect().bottom);
            return Math.max(...bottoms) - bar.getBoundingClientRect().top;
          });
          expect(below, 'the bar covers the footer').toBeLessThanOrEqual(0);

          // axe and the spacing check inject a script, which a page with
          // scripts off refuses; the checks above are the scripts off ones.
          if (!scripts) return;
          await page.evaluate(() => window.scrollTo(0, 0));
          for (const scheme of ['light', 'dark']) {
            const view = { check: 'venue', palette: 'default', scheme, width, page: `venue ${language}` };
            viewed(view);
            await page.emulateMedia({ colorScheme: scheme });
            // The book button eases its colour; check where it settles.
            await page.evaluate(() => Promise.all(document.getAnimations().map((a) => a.finished)));
            expect(await axeViolations(page, view), `${scheme}`).toEqual([]);
            await shoot(page, `venue-${language}-${scheme}-${width}`, { fullPage: true });
          }
          await keepsTextSpacing(page);
        });
      }
    });
  }
}

// The phone bar at the narrowest width and the largest text size, where the
// Italian booking label wraps: the label stays inside its button, the button
// in the bar, and the bar off the footer.
for (const [language, path] of languages) {
  test.describe(`venue phone bar, ${language}, largest text`, () => {
    test.beforeAll(async () => {
      await useSettings({ palette: palettes[0], text_size: 1.25 });
    });
    test.afterAll(async () => {
      await useSettings({ palette: palettes[0] });
    });

    test('320', async ({ page }) => {
      await page.setViewportSize({ width: 320, height: 640 });
      await open(page, url(venue, path), 'h1');
      const boxes = await page.evaluate(() => {
        const box = (selector) => document.querySelector(selector)?.getBoundingClientRect().toJSON();
        return {
          label: box('.locanda-bar__label'),
          book: box('.locanda-bar__book'),
          bar: box('.locanda-bar'),
          lines: (() => {
            const label = document.querySelector('.locanda-bar__label');
            return label.scrollHeight - label.clientHeight;
          })(),
        };
      });
      expect(boxes.label.top, 'label below the button top').toBeGreaterThanOrEqual(boxes.book.top);
      expect(boxes.label.bottom, 'label above the button bottom').toBeLessThanOrEqual(boxes.book.bottom);
      expect(boxes.label.right, 'label inside the button').toBeLessThanOrEqual(boxes.book.right);
      expect(boxes.lines, 'the label is not cut').toBeLessThanOrEqual(0);
      expect(boxes.book.bottom, 'the button inside the bar').toBeLessThanOrEqual(boxes.bar.bottom);
      expect(boxes.bar.bottom, 'the bar on screen').toBeLessThanOrEqual(640);

      await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
      const below = await page.evaluate(() => {
        const bar = document.querySelector('.locanda-bar');
        const bottoms = [...document.querySelectorAll('.footer :is(p, a, div, section, fieldset)')]
          .filter((el) => el.checkVisibility() && !bar.contains(el))
          .map((el) => el.getBoundingClientRect().bottom);
        return Math.max(...bottoms) - bar.getBoundingClientRect().top;
      });
      expect(below, 'the bar covers the footer').toBeLessThanOrEqual(0);
    });
  });
}

// The price list and gallery are the front page's tiles: the booking page
// runs neither gather.
if (languages.length) {
  test('venue tiles stay on the front page', async ({ page }) => {
    await useSettings({ palette: palettes[0] });
    await open(page, url(venue, '/book'), 'h1');
    for (const tile of ['.tile--venue_prices', '.tile--venue_gallery']) {
      await expect(page.locator(tile), `${tile} on /book`).toHaveCount(0);
    }
  });
}
