// Pietra's comments as a conversation (themes/pietra/static/css/pietra.css),
// on the six deep family thread: above 30rem a reply to depth 3 sits inside
// its parent's card and deeper replies are sibling cards at depth 3's
// indent; at 30rem and below no card holds another; at either width no card
// runs past the screen's edge and a reply from depth 4 says whom it answers.
import { expect } from '@playwright/test';
import { lineage, open, pages, palettes, test, useSettings } from './demo.mjs';

if (lineage.includes('pietra')) {
  const [, thread, shows] = pages.find(([name]) => name === 'thread');

  test.describe('conversation', () => {
    test.beforeAll(async () => {
      await useSettings({ palette: palettes[0] });
    });

    for (const width of [390, 1440]) {
      test(`the thread at ${width}`, async ({ page }) => {
        await page.setViewportSize({ width, height: 900 });
        await open(page, thread, shows);
        const comments = await page.locator('.comments__item > .comment').evaluateAll((articles) =>
          articles.map((article) => {
            const filled = (el) => getComputedStyle(el).backgroundColor !== 'rgba(0, 0, 0, 0)';
            const box = article.getBoundingClientRect();
            const item = article.parentElement;
            const parent = item.parentElement.closest('.comments__item');
            const outer = parent?.getBoundingClientRect();
            const answers = article.querySelector(':scope > .comment__in-reply-to');
            return {
              depth: Number(article.className.match(/comment--depth-(\d+)/)[1]),
              card: filled(article) || filled(item),
              itemCard: filled(item),
              insideParent: !!outer && box.left >= outer.left && box.right <= outer.right && box.top >= outer.top,
              parentIsCard: !!parent && filled(parent),
              right: box.right,
              answers: answers ? answers.checkVisibility() : null,
            };
          }));
        expect(Math.max(...comments.map((c) => c.depth))).toBeGreaterThanOrEqual(6);
        for (const c of comments) {
          expect(c.card, `depth ${c.depth} is a card`).toBe(true);
          expect(c.right, `depth ${c.depth} within the screen`).toBeLessThanOrEqual(width);
          if (c.depth >= 4) expect(c.answers, `depth ${c.depth} says whom it answers`).toBe(true);
          if (width > 480) {
            if (c.depth >= 1 && c.depth <= 3) expect(c.parentIsCard && c.insideParent, `depth ${c.depth} inside its parent's card`).toBe(true);
            if (c.depth >= 4) expect(c.parentIsCard, `depth ${c.depth} a sibling card`).toBe(false);
          } else {
            expect(c.itemCard, `depth ${c.depth} holds no other card`).toBe(false);
          }
        }
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      });
    }
  });
}
