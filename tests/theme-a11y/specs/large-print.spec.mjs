// Large print, 200% text: the site's largest text size (1.25) and browser
// zoom 160% on a 1280 by 800 window, a viewport of 800 by 500 CSS pixels at
// 1.6 device pixels each. The page still reflows and keeps text spacing.
import { keepsTextSpacing, reflows } from './checks.mjs';
import { eachView, palettes, shoot, test } from './demo.mjs';

test.use({ bypassCSP: true, deviceScaleFactor: 1.6 });

eachView(
  async (page, view) => {
    if (view.page === 'thread' && view.palette === palettes[0]) {
      await page.getByRole('link', { name: 'the fig tree' }).scrollIntoViewIfNeeded();
      await shoot(page, `large-print-${view.scheme}`);
    }
    await reflows(page);
    await keepsTextSpacing(page);
  },
  'large print',
  { settings: { text_size: 1.25 }, sizes: [{ width: 800, height: 500 }] },
);
