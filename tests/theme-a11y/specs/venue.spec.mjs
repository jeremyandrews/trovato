// A venue's front page (docs/design/themes.md, "Locanda"), on the farm stay
// demo, in English and Italian, phone and desktop, scripts on and off: it
// opens with the photo and the name readable below it, the book action is in
// view without scrolling, the map links are there, nothing runs past the
// screen's edge, the phone's quick actions bar never covers the footer, and,
// with scripts on, axe finds nothing in either scheme (the Italian page is checked only here,
// which keeps the shard inside the job's time).
import { expect } from '@playwright/test';
import { axeViolations, keepsTextSpacing } from './checks.mjs';
import { open, shoot, test, url, viewed } from './demo.mjs';

const venue = process.env.THEME_SITE || { locanda: 'venue' }[process.env.THEME || 'foglio'];

for (const [language, path] of venue === 'venue' ? [['en', '/'], ['it', '/it']] : []) {
  for (const scripts of [true, false]) {
    test.describe(`venue front page, ${language}, scripts ${scripts ? 'on' : 'off'}`, () => {
      test.use({ javaScriptEnabled: scripts });

      for (const width of [390, 1440]) {
        test(`${width}`, async ({ page }) => {
          await page.setViewportSize({ width, height: 844 });
          await open(page, url(venue, path), 'h1');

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
