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

if (theme === 'stock') {
  eachView(async (page) => {
    await expect(page.locator('.site-header')).toBeVisible();
    await expect(page.locator('.site-footer')).toBeVisible();
    const result = await new AxeBuilder({ page }).withRules(['color-contrast']).analyze();
    expect(result.violations).toEqual([]);
  }, 'owner colours', {
    settings: { custom_palette: { page: '#fff8e7', text: '#2b2118', accent: '#b5451b' } },
    list: pages.filter(([name]) => name === 'front'),
  });
}
