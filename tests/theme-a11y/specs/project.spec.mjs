// A project's front page and docs pages, for a theme whose front page
// signature is the project's (docs/design/themes.md, "Manuale"), in English
// and Italian: every check at each value of each structural option, scripts on
// and off; the tree, the text and the contents in columns where they fit and
// folded where they do not; and no anchor under the header that stays in view.
import { expect } from '@playwright/test';
import { axeViolations, focusVisible, keepsTextSpacing, reflows } from './checks.mjs';
import { open, palettes, signature, structural, test, url, useSettings, viewed } from './demo.mjs';

const docs = (language) => [url('progetto', `${language}/docs/reference`), 'h1.item__title'];
const box = (page, selector) => page.locator(selector).first().boundingBox();

if (signature === 'project') {
  const options = Object.entries(structural).flatMap(([key, values]) => values.map((value) => [key, value]));
  for (const [key, value] of options) {
    for (const scripts of [true, false]) {
      const option = `${key} ${value}, scripts ${scripts ? 'on' : 'off'}`;
      test.describe(`project, ${option}`, () => {
        test.use({ javaScriptEnabled: scripts });
        test.beforeAll(async () => {
          await useSettings({ palette: palettes[0], [key]: value });
        });

        for (const [language, prefix] of [['en', ''], ['it', '/it']]) {
          for (const [name, address, shows] of [
            ['front', url('progetto', prefix || '/'), '.project__docs'],
            ['docs', ...docs(prefix)],
          ]) {
            for (const scheme of ['light', 'dark']) {
              for (const width of [320, 390, 1440]) {
                test(`${name}, ${language}, ${scheme}, ${width}`, async ({ page }) => {
                  const view = { check: 'project', option: `${option}, ${language}`, scheme, width, page: name };
                  viewed(view);
                  await page.emulateMedia({ colorScheme: scheme });
                  await page.setViewportSize({ width, height: width === 320 ? 256 : 900 });
                  await open(page, address, shows);
                  await expect(page.locator('html')).toHaveAttribute('lang', language);
                  // axe injects a script, which a page with scripts off refuses.
                  if (scripts) expect(await axeViolations(page, view)).toEqual([]);
                  await focusVisible(page);
                  await reflows(page);
                  if (width === 320) await keepsTextSpacing(page);
                });
              }
            }
          }
        }
      });
    }
  }

  for (const sidebar of structural.sidebar) {
    test.describe(`project, sidebar ${sidebar}`, () => {
      test.beforeAll(async () => {
        await useSettings({ palette: palettes[0], sidebar });
      });

      test('the docs columns, 1440', async ({ page }) => {
        await page.setViewportSize({ width: 1440, height: 900 });
        await open(page, ...docs(''));
        const [tree, text, contents] = [
          await box(page, '.region--sidebar'),
          await box(page, '.item__content'),
          await box(page, '.region--sidebar_second'),
        ];
        expect(contents.x, 'the contents after the text').toBeGreaterThanOrEqual(text.x + text.width);
        if (sidebar === 'left') expect(tree.x + tree.width).toBeLessThanOrEqual(text.x);
        if (sidebar === 'right') expect(tree.x).toBeGreaterThanOrEqual(text.x + text.width);
        if (sidebar === 'none') expect(tree.y + tree.height).toBeLessThanOrEqual(text.y);
        await expect(page.locator('.docs-tree__link').first()).toBeVisible({ visible: sidebar !== 'none' });
        await expect(page.locator('.page-contents__item a').first()).toBeVisible();
      });
    });
  }

  test.describe('project, the default settings', () => {
    test.beforeAll(async () => {
      await useSettings({ palette: palettes[0] });
    });

    test('a long word in a name or a title widens nothing, 320', async ({ page }) => {
      await page.setViewportSize({ width: 320, height: 256 });
      await open(page, url('progetto'), '.project__docs');
      for (const selector of ['.site-branding__name', '.project__button', '.project__card-title a', '.project__news h3 a']) {
        await page.locator(selector).first().evaluate((link) => { link.textContent = 'CANAPO_MAX_PARALLEL_JOBS'.repeat(3); });
      }
      await reflows(page);
    });

    test('an anchor lands below the header', async ({ page }) => {
      await page.setViewportSize({ width: 1440, height: 900 });
      await open(page, ...docs(''));
      const link = page.locator('.page-contents__item a').nth(1);
      const target = (await link.getAttribute('href')).slice(1);
      await link.click();
      const header = await box(page, '.header');
      expect(header.y, 'the header stays').toBe(0);
      expect((await box(page, `[id="${target}"]`)).y).toBeGreaterThanOrEqual(header.height);
    });

    test.describe('with scripts off', () => {
      test.use({ javaScriptEnabled: false });

      test('the tree and the contents unfold from the keyboard, 390', async ({ page }) => {
        await page.setViewportSize({ width: 390, height: 900 });
        await open(page, ...docs(''));
        for (const [nav, link] of [['.docs-tree', '.docs-tree__link'], ['.page-contents', '.page-contents__item a']]) {
          const first = page.locator(link).first();
          await expect(first).toBeHidden();
          await page.locator(`${nav} > .docs-fold > summary`).focus();
          await page.keyboard.press('Enter');
          await expect(first).toBeVisible();
        }
      });
    });
  });
}
