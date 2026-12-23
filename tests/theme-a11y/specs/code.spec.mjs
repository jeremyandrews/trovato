// Code, patches and quoted mail in text (content::readable), in every theme:
// a block with a line over 20 columns is a named region a keyboard can
// scroll, and a patch's lines and a quote's depth are told in words and
// markers, never by colour alone. On Cronaca, which styles them: an 80
// column patch line fits at 1440, the tints differ in lightness, and each
// quote has a bar and a `>` of its own.
import { expect } from '@playwright/test';
import { reflows } from './checks.mjs';
import { open, pages, palettes, shoot, test, theme, useSettings } from './demo.mjs';

const [, post, shows] = pages.find(([name]) => name === 'code');

test.beforeAll(async () => {
  await useSettings({ palette: palettes[0] });
});

for (const width of [390, 1440]) {
  test(`code regions, ${width}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await open(page, post, shows);
    await reflows(page);
    for (const name of ['Code: c', 'Patch']) {
      const block = page.getByRole('region', { name, exact: true });
      await expect(block).toHaveAttribute('tabindex', '0');
      const scrolls = await block.evaluate((el) => el.scrollWidth > el.clientWidth);
      if (theme === 'cronaca') expect(scrolls, `${name} scrolls at ${width}`).toBe(width === 390);
      if (!scrolls) continue;
      await block.focus();
      await page.keyboard.press('ArrowRight');
      await expect.poll(() => block.evaluate((el) => el.scrollLeft)).toBeGreaterThan(0);
    }
  });
}

test('patch lines and quote depth do not rely on colour', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, post, shows);
  for (const [kind, marker] of [['added', '+'], ['removed', '-'], ['hunk', '@@']]) {
    const lines = await page.locator(`.diff-line--${kind}`).allTextContents();
    expect(lines.length, `${kind} lines`).toBeGreaterThan(0);
    expect(lines.filter((line) => !line.startsWith(marker)), `${kind} lines with no ${marker}`).toEqual([]);
  }
  // Each deeper quote starts further in than the one around it.
  const starts = await page.locator('.item__content blockquote').evaluateAll((quotes) =>
    quotes.map((quote) => [quote.className, quote.querySelector(':scope > p').getBoundingClientRect().left]));
  expect(starts.map(([depth]) => depth)).toEqual(['quote-depth-1', 'quote-depth-2', 'quote-depth-3']);
  if (theme !== 'cronaca') return;

  expect(starts[1][1], 'depth 2 is further in').toBeGreaterThan(starts[0][1]);
  expect(starts[2][1], 'depth 3 is further in').toBeGreaterThan(starts[1][1]);
  const quotes = await page.locator('.item__content blockquote').evaluateAll((all) =>
    all.map((quote) => [getComputedStyle(quote, '::before').content, parseFloat(getComputedStyle(quote).borderInlineStartWidth) > 0]));
  expect(quotes).toEqual(Array(3).fill(['"> " / ""', true]));
  await page.locator('.diff-line--removed').first().scrollIntoViewIfNeeded();
  await shoot(page, 'patch');
});
