// Pietra's comments as a conversation (themes/pietra/static/css/pietra.css),
// on the six deep family thread: above 30rem a reply to depth 3 sits inside
// its parent's card and deeper replies are sibling cards at depth 3's
// indent; at 30rem and below no card holds another and every reply says whom
// it answers; at either width no card runs past the screen's edge and a reply
// from depth 4 says whom it answers; and just above 30rem, where the nested
// cards are narrowest, a comment's links stay inside its card. Then the story
// page itself: its words at the site's measure, and its lead photo kept when
// list photos are off.
import { expect } from '@playwright/test';
import { lineage, open, pages, palettes, signIn, test, useSettings } from './demo.mjs';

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
              insideParent: !!outer && box.left >= outer.left && box.right <= outer.right &&
                box.top >= outer.top && box.bottom <= outer.bottom,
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
          if (c.depth >= 1 && c.depth <= 3) {
            // A phone stacks every reply as a sibling card, so each says whom
            // it answers; a wider screen nests it in its parent's card instead.
            expect(c.answers, `depth ${c.depth} says whom it answers at ${width}`).toBe(width <= 480);
          }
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

    // The narrowest screen that nests cards leaves a depth 3 comment its
    // least width, and the journal's owner has all three of its links.
    test("a comment's links stay in its card at 481", async ({ page }) => {
      await page.setViewportSize({ width: 481, height: 900 });
      await signIn(page);
      await open(page, thread, shows);
      const comments = await page.locator('.comments__item > .comment').evaluateAll((articles) =>
        articles.map((article) => {
          const box = article.getBoundingClientRect();
          const links = [...article.querySelectorAll(':scope > .comment__footer a')].map((a) => a.getBoundingClientRect());
          return {
            depth: Number(article.className.match(/comment--depth-(\d+)/)[1]),
            links: links.length,
            past: Math.max(...links.map((link) => link.right)) - box.right,
            overlap: links.some((a, i) => links.slice(i + 1).some((b) =>
              a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom)),
          };
        }));
      expect(comments.some((c) => c.depth >= 3)).toBe(true);
      for (const c of comments) {
        expect(c.links, `depth ${c.depth} has Reply, Edit and Delete`).toBe(3);
        expect(c.past, `depth ${c.depth}: pixels its links run past its card`).toBeLessThanOrEqual(0);
        expect(c.overlap, `depth ${c.depth}: links overlap`).toBe(false);
      }
    });
  });

  // The width of the story's first paragraph and of its lead photo.
  const story = (page) =>
    page.evaluate(() => ({
      text: document.querySelector('.item__content p').getBoundingClientRect().width,
      photo: document.querySelector('.story__photo')?.checkVisibility() ?? false,
      photoWidth: document.querySelector('.story__photo')?.getBoundingClientRect().width ?? 0,
    }));

  test.describe('story page, words at the measure', () => {
    for (const line_length of ['narrow', 'wide']) {
      test(`line_length ${line_length}`, async ({ page }) => {
        await useSettings({ palette: palettes[0], line_length });
        await page.setViewportSize({ width: 1440, height: 900 });
        await open(page, thread, shows);
        const { text, photoWidth } = await story(page);
        const measure = { narrow: 45, wide: 75 }[line_length];
        // The measure in pixels, in the paragraph's own face and size.
        const most = await page.evaluate((chars) => {
          const probe = document.createElement('div');
          probe.style.inlineSize = `${chars}ch`;
          document.querySelector('.item__content p').append(probe);
          const width = probe.getBoundingClientRect().width;
          probe.remove();
          return width;
        }, measure);
        const column = await page.evaluate(() => document.querySelector('.page-layout__main').getBoundingClientRect().width);
        expect(text, `${line_length} text width`).toBeLessThanOrEqual(most + 1);
        expect(text, `${line_length} text width`).toBeGreaterThanOrEqual(Math.min(most, column) - 1);
        expect(photoWidth, 'the photo keeps the column').toBeGreaterThanOrEqual(text);
      });
    }
  });

  test.describe('featured images off', () => {
    test.beforeAll(async () => {
      await useSettings({ palette: palettes[0], featured_images: 'off' });
    });
    test.afterAll(async () => {
      await useSettings({ palette: palettes[0] });
    });

    test('the story page keeps its lead photo, the list hides it', async ({ page }) => {
      await page.setViewportSize({ width: 1440, height: 900 });
      await open(page, thread, shows);
      expect((await story(page)).photo, 'the story page shows its photo').toBe(true);
      const [, front, heading] = pages.find(([name]) => name === 'front');
      await open(page, front, heading);
      const shown = await page.locator('.post-list .story__photo').evaluateAll((photos) =>
        photos.map((photo) => photo.checkVisibility()));
      expect(shown.length, 'the front page has stories with photos').toBeGreaterThan(0);
      expect(shown.every((visible) => !visible), 'no list photo shows').toBe(true);
    });
  });
}
