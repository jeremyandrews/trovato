// Every token option on its own at each of its values (for the text size,
// its two ends; for the accent, four hues a quarter of the wheel apart; for
// a face, each font but its default, which every other option uses), the
// rest as the theme sets them, on the front page, the thread, a listing
// (search) and login: axe at 1440, then reflow and text spacing at 320 by
// 256. Every structural value the theme offers likewise, with axe in both
// modes at 390 and 1440.
import { expect } from '@playwright/test';
import { axeViolations, keepsTextSpacing, reflows } from './checks.mjs';
import { defaultFaces, fonts, open, pages, palettes, structural, test, useSettings, viewed } from './demo.mjs';

test.use({ bypassCSP: true });

const swept = pages.filter(([name]) => ['front', 'thread', 'search', 'login'].includes(name));
const options = [
  ...[1, 1.25].map((text_size) => ({ text_size })),
  ...['narrow', 'medium', 'wide'].map((line_length) => ({ line_length })),
  ...['airy', 'regular', 'compact'].map((density) => ({ density })),
  ...fonts.flatMap((font) =>
    Object.entries(defaultFaces).filter(([, face]) => face !== font).map(([key]) => ({ [key]: font })),
  ),
  ...['device', 'light', 'dark'].map((scheme) => ({ scheme })),
  ...palettes.map((palette) => ({ palette })),
  ...['#ff0000', '#80ff00', '#00ffff', '#8000ff'].map((accent) => ({ accent })),
];

const axe = async (page, view) => expect(await axeViolations(page, view)).toEqual([]);
const narrow = [320, 256, 'light', async (page) => {
  await reflows(page);
  await keepsTextSpacing(page);
}];
const tokenViews = [[1440, 900, 'light', axe], narrow];
const structuralViews = [
  ...['light', 'dark'].flatMap((scheme) => [390, 1440].map((width) => [width, 900, scheme, axe])),
  narrow,
];

for (const [option, views] of [
  ...options.map((option) => [option, tokenViews]),
  ...structural.map((option) => [option, structuralViews]),
]) {
  const label = Object.entries(option).map(([key, value]) => `${key} ${value}`).join(', ');
  test.describe(`sweep, ${label}`, () => {
    test.beforeAll(async () => {
      try {
        await useSettings({ palette: palettes[0], ...option });
      } catch (error) {
        // A face the font budget refuses beside the theme's other default
        // face is a pair no owner can save: it is swept beside the system
        // stack instead.
        const [face] = Object.keys(option);
        if (!/font budget/.test(error.message) || !(face in defaultFaces)) throw error;
        const other = face === 'font_heading' ? 'font_body' : 'font_heading';
        await useSettings({ palette: palettes[0], ...option, [other]: 'system-sans' });
      }
    });

    for (const [name, address, shows] of swept) {
      for (const [width, height, scheme, check] of views) {
        test(`${name}, ${scheme}, ${width}`, async ({ page }) => {
          const view = { check: 'sweep', option: label, scheme, width, page: name };
          viewed(view);
          await page.emulateMedia({ colorScheme: scheme });
          await page.setViewportSize({ width, height });
          await open(page, address, shows);
          await check(page, view);
        });
      }
    }
  });
}
