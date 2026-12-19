// Every palette, light and dark, phone and desktop, every page: axe with the
// WCAG 2.2 A and AA tags finds nothing, and the page asks no other host for
// anything. Incomplete results (what axe could not decide) are recorded for
// the run's summary, not failed. The front page and the thread are kept as
// screenshots.
import AxeBuilder from '@axe-core/playwright';
import { expect } from '@playwright/test';
import { axeViolations } from './checks.mjs';
import { eachView, pages, shoot, theme } from './demo.mjs';

const SHOTS = ['front', 'thread'];

eachView(async (page, view) => {
  const violations = await axeViolations(page, view);
  if (SHOTS.includes(view.page)) {
    await shoot(page, `${view.palette}-${view.scheme}-${view.width}-${view.page}`, { fullPage: true });
  }
  expect(violations).toEqual([]);
}, 'axe');

// Stock with an owner's colours, in both modes since the owner follows the
// device. A footer tile is added as the tile service draws one, and the
// current menu link is checked hovered, the two places a reversed pair or a
// hover fill could meet the text's own colour.
if (theme === 'stock') {
  const TILE = '<div class="region region--footer"><div class="tile tile--custom tile--owner" id="tile-owner">' +
    '<h3 class="tile__title">Owner</h3><div class="tile__content"><p>Words and <a href="/">a link</a>.</p></div></div></div>';
  eachView(async (page, view) => {
    await expect(page.locator('.site-header')).toBeVisible();
    await page.locator('.site-footer').evaluate((footer, tile) => footer.insertAdjacentHTML('afterbegin', tile), TILE);
    const contrast = () => new AxeBuilder({ page }).withRules(['color-contrast']).analyze();
    const found = (result) => ({
      violations: result.violations.flatMap((v) => v.nodes.map((n) => n.target.join(' '))),
      undecided: result.incomplete.flatMap((r) => r.nodes.map((n) => n.target.join(' ')))
        .filter((target) => /site-(header|footer)|tile/.test(target)),
    });
    expect(found(await contrast())).toEqual({ violations: [], undecided: [] });
    const active = page.locator('.site-nav__link--active').first();
    if (view.width === 1440) await expect(active).toBeVisible();
    if (await active.isVisible()) {
      await active.hover();
      await page.evaluate(() => Promise.all(document.getAnimations().map((a) => a.finished)));
      expect(found(await contrast())).toEqual({ violations: [], undecided: [] });
    }
  }, 'owner colours', {
    settings: { scheme: 'device', custom_palette: { page: '#fff8e7', text: '#2b2118', accent: '#b5451b' } },
    list: pages.filter(([name]) => name === 'front'),
  });
}
