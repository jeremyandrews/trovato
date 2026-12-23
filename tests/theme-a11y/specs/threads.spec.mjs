// Cronaca's 40 comment thread: a rule per level to depth 6, or 3 on a phone,
// with a readable line at every depth; whom a reply answers in its heading;
// and a disclosure around each thread's replies, worked by the keyboard with
// scripts off.
import { expect } from '@playwright/test';
import { reflows } from './checks.mjs';
import { open, pages, palettes, test, theme, useSettings } from './demo.mjs';

if (theme === 'cronaca') {
  const [, post, shows] = pages.find(([name]) => name === 'code');

  test.beforeAll(async () => {
    await useSettings({ palette: palettes[0] });
  });

  for (const [width, cap] of [[390, 3], [1440, 6]]) {
    test(`thread levels, ${width}`, async ({ page }) => {
      await page.setViewportSize({ width, height: 900 });
      await open(page, post, shows);
      await reflows(page);
      const comments = await page.locator('.comment').evaluateAll((all) =>
        all.map((comment) => {
          let rules = 0;
          for (let at = comment; at; at = at.parentElement) {
            rules += at.matches('.comments__replies') && parseFloat(getComputedStyle(at).borderInlineStartWidth) > 0;
          }
          // The line's length in letters, by a sentence that has them all.
          const sample = document.createElement('span');
          sample.textContent = 'the quick brown fox jumps over a lazy dog';
          sample.style.whiteSpace = 'nowrap';
          const body = comment.querySelector('.comment__body');
          body.append(sample);
          const letters = (body.clientWidth / sample.getBoundingClientRect().width) * sample.textContent.length;
          sample.remove();
          return {
            depth: Number(comment.className.match(/comment--depth-(\d+)/)[1]),
            rules,
            letters,
            answers: comment.querySelector('.comment__heading .comment__re')?.textContent ?? '',
            repeated: comment.querySelector('.comment__in-reply-to')?.checkVisibility() ?? false,
          };
        }));
      expect(comments).toHaveLength(40);
      expect(Math.max(...comments.map((c) => c.depth))).toBe(8);
      for (const c of comments) {
        expect(c.rules, `rules at depth ${c.depth}`).toBe(Math.min(c.depth, cap));
        expect(c.letters, `line length at depth ${c.depth}`).toBeGreaterThan(35);
        expect(c.answers, `depth ${c.depth}`).toMatch(c.depth ? /^re: \S/ : /^$/);
        expect(c.repeated, `depth ${c.depth} says it once`).toBe(false);
      }
    });
  }

  test.describe('scripts off', () => {
    test.use({ javaScriptEnabled: false });

    test('a thread folds and unfolds from the keyboard', async ({ page }) => {
      await open(page, post, shows);
      const thread = page.locator('.comment-thread').first();
      const summary = thread.locator('summary');
      const top = page.locator('.comment--depth-0').first();
      const reply = thread.locator('.comment').first();
      await expect(summary).toHaveText('Thread by Dmitri Volkov, 8 replies');
      await expect(reply).toBeVisible();
      await summary.press('Enter');
      await expect(reply).toBeHidden();
      await expect(top).toBeVisible();
      await summary.press('Enter');
      await expect(reply).toBeVisible();
    });
  });
}
