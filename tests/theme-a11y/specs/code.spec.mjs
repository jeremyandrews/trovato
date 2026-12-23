// Code, patches and quoted mail in text (content::readable), in every theme:
// a block with a line over 20 columns is a named region a keyboard can
// scroll, and a patch's lines and a quote's depth are told in words and
// markers, never by colour alone. On Cronaca, which styles them: an 80
// column patch line fits at 1440, added and removed lines have tints of their
// own (theme::palette checks how far apart they are), and each quote has a
// bar and a `>` of its own.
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

test('a patch keeps its markers first on a right to left page', async ({ page }) => {
  await open(page, post, shows);
  await page.evaluate(() => { document.documentElement.dir = 'rtl'; });
  const [marker, line] = await page.locator('.diff-line--added').first().evaluate((added) => {
    const range = document.createRange();
    range.setStart(added.firstChild, 0);
    range.setEnd(added.firstChild, 1);
    return [range.getBoundingClientRect().left, added.getBoundingClientRect().left];
  });
  expect(marker).toBeCloseTo(line, 0);
});

test('preformatted prose follows a right to left page', async ({ page }) => {
  await open(page, post, shows);
  const direction = await page.locator('.item__content').evaluate((content) => {
    document.documentElement.dir = 'rtl';
    const prose = document.createElement('pre');
    prose.textContent = 'שלום';
    content.append(prose);
    return getComputedStyle(prose).direction;
  });
  expect(direction).toBe(theme === 'manuale' ? 'ltr' : 'rtl');
});

test('patch lines and quote depth do not rely on colour', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, post, shows);
  const patch = page.locator('pre:has(.diff-line) > code');
  const lines = await patch.locator('.diff-line').evaluateAll((all) =>
    all.map((line) => [line.textContent, line.className, getComputedStyle(line).backgroundColor]));
  // The demo's patch changes no line that starts `-- ` or `++ `.
  const kinds = [[/^(---|\+\+\+) /, ''], [/^\+/, 'added'], [/^-/, 'removed'], [/^@@/, 'hunk'], [/^/, '']];
  const classes = (text) => {
    const [, kind] = kinds.find(([marker]) => marker.test(text));
    return kind ? `diff-line diff-line--${kind}` : 'diff-line';
  };
  expect(lines.map(([text]) => text).join('\n')).toBe((await patch.textContent()).trimEnd());
  expect(lines.map(([text, name]) => [text, name])).toEqual(lines.map(([text]) => [text, classes(text)]));
  expect(new Set(lines.map(([, name]) => name)).size, 'plain, added, removed and hunk lines').toBe(4);
  // Each deeper quote starts further in than the one around it.
  const starts = await page.locator('.item__content blockquote').evaluateAll((quotes) =>
    quotes.map((quote) => [quote.className, quote.querySelector(':scope > p').getBoundingClientRect().left]));
  expect(starts.map(([depth]) => depth)).toEqual(['quote-depth-1', 'quote-depth-2', 'quote-depth-3']);
  if (theme !== 'cronaca') return;

  expect(starts[1][1], 'depth 2 is further in').toBeGreaterThan(starts[0][1]);
  expect(starts[2][1], 'depth 3 is further in').toBeGreaterThan(starts[1][1]);
  // One tint for every added line, one for every removed line, none for the rest.
  const tints = new Set(lines.map(([, name, tint]) => `${name.replace('diff-line--hunk', '').trim()} ${tint}`));
  expect(tints.size, `a tint for each kind: ${[...tints]}`).toBe(3);
  expect(new Set(lines.map(([, , tint]) => tint)).size, `three backgrounds: ${[...tints]}`).toBe(3);
  const quotes = await page.locator('.item__content blockquote').evaluateAll((all) =>
    all.map((quote) => [getComputedStyle(quote, '::before').content, parseFloat(getComputedStyle(quote).borderInlineStartWidth) > 0]));
  expect(quotes).toEqual(Array(3).fill(['"> " / ""', true]));
  await page.locator('.diff-line--removed').first().scrollIntoViewIfNeeded();
  await shoot(page, 'patch');
});
