// The structure a screen reader user moves by (docs/design/themes.md,
// "Structure for assistive technology"): one h1, the landmarks, the skip
// link first, `lang` and `dir`, comment replies nested in their parent's
// list, no caption repeated as alt text, and no text drawn over an image.
import { expect } from '@playwright/test';
import { open, pages, palettes, structural, test, theme, useSettings } from './demo.mjs';

// The theme's last palette, whichever checks ran before these.
test.beforeAll(async () => {
  await useSettings({ palette: palettes.at(-1) });
});

for (const [name, address, shows] of pages) {
  test(`${name} has the structure`, async ({ page }) => {
    await open(page, address, shows);
    await expect(page.locator('h1')).toHaveCount(1);
    await expect(page.getByRole('banner')).toHaveCount(1);
    await expect(page.getByRole('main')).toHaveCount(1);
    await expect(page.getByRole('contentinfo')).toHaveCount(1);
    for (const nav of await page.getByRole('navigation').all()) {
      await expect(nav).toHaveAttribute('aria-label', /\S/);
    }
    await expect(page.locator('html')).toHaveAttribute('lang', /^[a-z]{2}/);
    await expect(page.locator('html')).toHaveAttribute('dir', /^(ltr|rtl)$/);

    // First in the tab order, whatever field a form focuses on load: first
    // in the document of everything Tab reaches, and nothing ahead of the
    // document order by a positive tabindex.
    const first = page
      .locator(
        ':is(a[href], button, input, select, textarea, [tabindex]):not([tabindex^="-"]):not([disabled])',
      )
      .first();
    const jumps = await page.evaluate(() =>
      [...document.querySelectorAll('[tabindex]')].filter((el) => el.tabIndex > 0).map((el) => el.outerHTML.slice(0, 80)));
    expect(jumps, 'positive tabindex').toEqual([]);
    await expect(first).toHaveAttribute('href', '#main-content');
    await first.focus();
    await expect(first).toBeInViewport();

    if (name === 'thread') {
      // The image checks below must have an image to judge.
      const image = page.locator('main img').first();
      await expect(image, 'the thread shows an image').toBeVisible();
      await image.scrollIntoViewIfNeeded();
      await expect
        .poll(() => image.evaluate((img) => img.complete && img.naturalWidth > 0), 'the lead image loads')
        .toBe(true);
    }

    const { repeated, covered } = await page.evaluate(() => {
      const images = [...document.images].filter((img) => img.checkVisibility());
      const repeated = images
        .filter((img) => {
          const caption = img.closest('figure')?.querySelector('figcaption')?.textContent.trim();
          return caption && caption === img.alt.trim();
        })
        .map((img) => img.src);
      const boxes = images.map((img) => img.getBoundingClientRect());
      const covered = [];
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
      for (let text = walker.nextNode(); text; text = walker.nextNode()) {
        if (!text.textContent.trim() || !text.parentElement.checkVisibility()) continue;
        const range = document.createRange();
        range.selectNodeContents(text);
        for (const r of range.getClientRects()) {
          if (boxes.some((b) => r.left < b.right && b.left < r.right && r.top < b.bottom && b.top < r.bottom)) {
            covered.push(text.textContent.trim().slice(0, 40));
          }
        }
      }
      return { repeated, covered };
    });
    expect(repeated, 'captions repeated as alt').toEqual([]);
    expect(covered, 'text over an image').toEqual([]);
  });
}

// A tile chooses its title's level (`title_heading`) for the outline alone: the
// title is drawn the same at each, in the sidebar, the footer and the text.
test('a tile title looks the same at every heading level', async ({ page }) => {
  const [, address, shows] = pages.find(([name]) => name === 'front');
  await open(page, address, shows);
  const looks = await page.evaluate(() => {
    const drawn = (region, holder, level) => {
      const tile = document.createElement('div');
      tile.className = `region region--${region}`;
      tile.innerHTML = '<div class="tile tile--gather_query"></div>';
      const title = document.createElement(`h${level}`);
      title.className = 'tile__title';
      title.textContent = 'The same title';
      tile.firstChild.append(title);
      holder.append(tile);
      const style = getComputedStyle(title);
      const look = Object.fromEntries([...style].map((name) => [name, style.getPropertyValue(name)]));
      tile.remove();
      return look;
    };
    const differing = [];
    for (const [region, selector] of [['sidebar', 'main'], ['content_top', 'main'], ['footer', 'footer']]) {
      const holder = [...document.querySelectorAll(selector)].at(-1);
      const two = drawn(region, holder, 2);
      for (const level of [3, 4]) {
        const other = drawn(region, holder, level);
        for (const name of Object.keys(two)) {
          if (two[name] !== other[name]) differing.push(`${region} h${level} ${name}: ${two[name]} is ${other[name]}`);
        }
      }
    }
    return differing;
  });
  expect(looks).toEqual([]);
});

test('replies nest in their parent comment list', async ({ page }) => {
  const [, address, shows] = pages.find(([name]) => name === 'thread');
  await open(page, address, shows);
  // The six deep thread: depth 5's comment sits five reply lists down.
  const deepest = page.locator('.comment--depth-5');
  await expect(deepest).toHaveCount(1);
  expect(
    await deepest.evaluate((el) => {
      let lists = 0;
      for (let at = el; at; at = at.parentElement) lists += at.matches('ol.comments__replies');
      return [lists, !!el.closest('ol.comments__list')];
    }),
  ).toEqual([5, true]);
});

// The customise screen names the value `none` "In the main column".
if (structural.sidebar?.length > 1 && structural.sidebar.includes('none')) {
  test('sidebar none puts the sidebars in the main column, 1440', async ({ page }) => {
    await useSettings({ palette: palettes.at(-1), sidebar: 'none' });
    await page.setViewportSize({ width: 1440, height: 900 });
    await open(page, ...pages.find(([name]) => name === 'front').slice(1));
    const [text, ...sidebars] = await page.evaluate(() => {
      const main = document.querySelector('.page-layout__main');
      for (const old of document.querySelectorAll('.page-layout__sidebar')) old.remove();
      const added = ['sidebar', 'sidebar_second'].map((region) => {
        const aside = document.createElement('aside');
        aside.className = `region region--${region} page-layout__sidebar`;
        aside.textContent = region;
        return aside;
      });
      main.after(...added);
      return [main, ...added].map((el) => el.getBoundingClientRect().toJSON());
    });
    // Manuale, and its child, keep the page contents, in the second, beside
    // the text.
    if (['manuale', 'trovato_rs'].includes(theme)) sidebars.pop();
    for (const sidebar of sidebars) {
      expect(sidebar.top).toBeGreaterThanOrEqual(text.bottom);
      expect(sidebar.width).toBe(text.width);
    }
  });
}
