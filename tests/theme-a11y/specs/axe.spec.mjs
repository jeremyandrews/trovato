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

// Links in the page builder's blocks on its dark and brand bands, and in a
// pale summary box inside one, on the theme's own page and colours. The blocks
// are added as templates/pb/ draws them, with their stylesheet last, as a
// Landing page has them. axe leaves a link of exactly its background's colour
// undecided, so undecided fails too.
const BLOCKS = (band) => `<section class="pb-section pb-section--pad-default pb-bg--${band}">
  <div class="pb-text-block"><p>Words and <a href="#band">a link</a>.</p></div>
  <div class="pb-feature"><div class="pb-feature__text"><a href="#band" class="pb-feature__link">Learn more</a></div></div>
  <figure class="pb-youtube"><figcaption class="pb-youtube__transcript"><a href="#band">View transcript</a></figcaption></figure>
  <aside class="pb-summary pb-summary--info"><div class="pb-text-block"><a href="#band">A link in the box</a></div></aside>
</section>`;
eachView(async (page) => {
  await page.addStyleTag({ url: '/static/css/page-builder.css' });
  for (const band of ['dark', 'brand']) {
    await page.locator('main').evaluate((main, blocks) => { main.innerHTML = blocks; }, BLOCKS(band));
    const unread = async (selector) => {
      const { violations, incomplete } = await new AxeBuilder({ page })
        .withRules(['color-contrast']).include(selector).analyze();
      return [...violations, ...incomplete].flatMap((r) => r.nodes.map((n) => n.target.join(' ')));
    };
    expect(await unread('main a'), `links on a ${band} band`).toEqual([]);
    await page.locator('.pb-feature__link').hover();
    await page.evaluate(() => Promise.all(document.getAnimations().map((a) => a.finished)));
    expect(await unread('.pb-feature__link'), `a hovered link on a ${band} band`).toEqual([]);
  }
}, 'block links', { sizes: [{ width: 1440, height: 900 }], list: pages.filter(([name]) => name === 'front') });

// Stock with an owner's colours, in both modes since the owner follows the
// device. A footer tile is added as the tile service draws one, and the
// current menu link is checked hovered: the places a reversed pair or a hover
// fill could meet the text's own colour.
if (theme === 'stock') {
  const TILE = '<div class="region region--footer"><div class="tile tile--custom tile--owner" id="tile-owner">' +
    '<h2 class="tile__title">Owner</h2><div class="tile__content"><p>Words and <a href="/">a link</a>.</p></div></div></div>';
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
