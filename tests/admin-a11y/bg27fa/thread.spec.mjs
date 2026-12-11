// The demo's comment threads as a screen reader user and a phone meet them:
// nested lists with one heading per comment, axe clean, no sideways scroll at
// 320 by 256, and "In reply to" where the phone stops indenting. With
// SCREENSHOTS set, also writes the review images to ../screenshots/bg27fa/.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { createHash } from 'node:crypto';

const port = process.env.DEMO_PORT || '3000';
const url = (blog, path = '/') => `http://${blog}.demo.test:${port}${path}`;

// The demo's ids: the first 16 bytes of SHA-256 over the row's key
// (crates/kernel/src/generate/demo.rs).
function item(blog, title) {
  const h = createHash('sha256').update(`demo:themes:item:${blog}:${title}`).digest('hex');
  return `/item/${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20, 32)}`;
}

const family = url('family', item('family', 'The roof is on'));
const kernel = url(
  'kernel',
  item('kernel', 'Merge window notes: a new reclaim heuristic lands in mm'),
);
const threads = [
  ['the family thread', family, 'The roof is on', 9],
  ['the kernel thread', kernel, 'Merge window notes: a new reclaim heuristic lands in mm', 40],
];

// Open a thread's post and check it is that post with all its comments, so a
// check never passes on an error page.
async function open(page, address, title, comments) {
  const response = await page.goto(address);
  expect(response?.ok(), `${address} answered ${response?.status()}`).toBe(true);
  await expect(page.locator('h1')).toHaveText(title);
  await expect(page.locator('.comments__list article.comment')).toHaveCount(comments);
}

test('the six deep thread is nested lists with a heading per comment', async ({ page }) => {
  await open(page, ...threads[0].slice(1));
  await expect(page.locator('ol.comments__list')).toMatchAriaSnapshot(`
    - list:
      - listitem:
        - article:
          - heading /^Nonna Rosa .* Finalmente$/ [level=3]
        - list:
          - listitem:
            - article:
              - heading /^Marta Bellandi / [level=4]
            - list:
              - listitem:
                - article:
                  - heading /^Giorgio Bellandi / [level=5]
                - list:
                  - listitem:
                    - article:
                      - heading /^Luca Bellandi / [level=6]
                    - list:
                      - listitem:
                        - article:
                          - heading /^Sofia Bellandi / [level=6]
                        - list:
                          - listitem:
                            - article:
                              - heading /^Nonna Rosa / [level=6]
                            - list:
                              - listitem:
                                - article:
                                  - heading /^Luca Bellandi .* Agreed$/ [level=6]
      - listitem:
        - article:
          - heading /^Pietro Ruggeri / [level=3]
  `);
});

for (const [name, address, title, comments] of threads) {
  test(`${name} is axe clean`, async ({ page }) => {
    await open(page, address, title, comments);
    // Colour is checked apart, below: stock draws the comment date in
    // --gray-400 and links in #6366f1 (4.46:1), as it did before this change;
    // palettes (part (d)) and the Theme accessibility job own those two.
    const results = await new AxeBuilder({ page })
      .disableRules(['color-contrast'])
      .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
      .analyze();
    expect(results.violations).toEqual([]);
  });

  test(`${name}'s own text passes colour contrast, on a phone too`, async ({ page }) => {
    // Every part of a comment but those two stock colours: the heading's
    // author and subject, "In reply to" (shown at 390), the body and the
    // footer's text.
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await open(page, address, title, comments);
      const results = await new AxeBuilder({ page })
        .include('.comments__list')
        .exclude('.comment__date')
        .exclude('.comments__list a')
        .withRules(['color-contrast'])
        .analyze();
      expect(results.violations, `at ${width}`).toEqual([]);
      expect(results.passes.length, `axe checked text at ${width}`).toBeGreaterThan(0);
    }
  });

  test(`${name} reflows at 320 by 256`, async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 256 });
    await open(page, address, title, comments);
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
    );
    expect(overflow).toBe(0);
  });
}

test('a phone stops indenting at depth 3 and says whom a reply answers', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, ...threads[0].slice(1));
  const indent = (depth) =>
    page
      .locator(`.comment--depth-${depth}`)
      .first()
      .evaluate((el) => el.getBoundingClientRect().left);
  expect(await indent(4)).toBe(await indent(3));
  expect(await indent(6)).toBe(await indent(3));
  expect(await indent(3)).toBeGreaterThan(await indent(2));
  await expect(page.locator('.comment--depth-4 .comment__in-reply-to')).toBeVisible();

  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(page.locator('.comment--depth-4 .comment__in-reply-to')).toBeHidden();
  expect(await indent(4)).toBeGreaterThan(await indent(3));
});

test('screenshots', async ({ page }) => {
  test.skip(!process.env.SCREENSHOTS, 'set SCREENSHOTS to write the review images');
  const dir = new URL('../screenshots/bg27fa/', import.meta.url).pathname;
  await page.setViewportSize({ width: 1440, height: 900 });
  for (const blog of ['sailing', 'family', 'kernel', 'photos', 'magazine']) {
    const response = await page.goto(url(blog));
    expect(response?.ok(), `${blog} answered ${response?.status()}`).toBe(true);
    await page.screenshot({ path: `${dir}${blog}-front-1440.png`, fullPage: true });
  }
  for (const [file, address, width] of [
    ['family-thread-390', family, 390],
    ['family-thread-1440', family, 1440],
    ['kernel-thread-1440', kernel, 1440],
  ]) {
    await page.setViewportSize({ width, height: 900 });
    await page.goto(address);
    await page.locator('#comments').screenshot({ path: `${dir}${file}.png` });
  }
});
