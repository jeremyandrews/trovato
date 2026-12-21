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
// current menu link is checked hovered: the places a reversed pair or a hover
// fill could meet the text's own colour.
if (theme === 'stock') {
  const TILE = '<div class="region region--footer"><div class="tile tile--custom tile--owner" id="tile-owner">' +
    '<h3 class="tile__title">Owner</h3><div class="tile__content"><p>Words and <a href="/">a link</a>.</p></div></div></div>';
  eachView(async (page, view) => {
    const targets = (results) => results.flatMap((r) => r.nodes.map((n) => n.target.join(' ')));
    const contrast = async (...within) => {
      const axe = new AxeBuilder({ page }).withRules(['color-contrast']);
      for (const selector of within) axe.include(selector);
      const result = await axe.analyze();
      return { violations: targets(result.violations), undecided: targets(result.incomplete) };
    };
    await expect(page.locator('.site-header')).toBeVisible();
    await page.locator('.site-footer').evaluate((footer, tile) => footer.insertAdjacentHTML('afterbegin', tile), TILE);
    expect((await contrast()).violations).toEqual([]);
    // axe leaves undecided any text beside a pseudo element with a fill, so
    // the 2px accent lines, under no text, go before the header and footer
    // are held to no undecided text either.
    await page.evaluate(() => {
      const sheet = [...document.styleSheets].at(-1);
      sheet.insertRule('.site-header::after, .site-footer::before { display: none }', sheet.cssRules.length);
    });
    const active = '.site-nav__link--active';
    expect(await contrast('.site-header', '.site-footer').then((r) => ({
      ...r, undecided: r.undecided.filter((t) => t !== active),
    }))).toEqual({ violations: [], undecided: [] });
    // The current link's fill is a one colour gradient, which axe never
    // decides; its ratio is measured here, hovered.
    const link = page.locator(active).first();
    if (view.width === 1440) await expect(link).toBeVisible();
    if (await link.isVisible()) {
      await link.hover();
      await page.evaluate(() => Promise.all(document.getAnimations().map((a) => a.finished)));
      const ratio = await link.evaluate((el) => {
        const pen = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
        const luminance = (colour) => {
          pen.clearRect(0, 0, 1, 1);
          pen.fillStyle = colour;
          pen.fillRect(0, 0, 1, 1);
          const [r, g, b] = [...pen.getImageData(0, 0, 1, 1).data.slice(0, 3)]
            .map((v) => (v / 255 <= 0.04045 ? v / 255 / 12.92 : ((v / 255 + 0.055) / 1.055) ** 2.4));
          return 0.2126 * r + 0.7152 * g + 0.0722 * b;
        };
        const style = getComputedStyle(el);
        const solid = style.backgroundImage.match(/^linear-gradient\((.+), \1\)$/)?.[1];
        const [a, b] = [luminance(style.color), luminance(solid ?? style.backgroundColor)];
        return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
      });
      expect(ratio).toBeGreaterThanOrEqual(4.5);
    }
  }, 'owner colours', {
    settings: { scheme: 'device', custom_palette: { page: '#fff8e7', text: '#2b2118', accent: '#b5451b' } },
    list: pages.filter(([name]) => name === 'front'),
  });
}
