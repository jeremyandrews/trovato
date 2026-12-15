// Every palette, light and dark, phone and desktop, every page: axe with the
// WCAG 2.2 A and AA tags finds nothing, and the page asks no other host for
// anything. Incomplete results (what axe could not decide) are recorded for
// the run's summary, not failed. The front page and the thread are kept as
// screenshots.
import { expect } from '@playwright/test';
import { axeViolations } from './checks.mjs';
import { eachView, shoot } from './demo.mjs';

const SHOTS = ['front', 'thread'];

eachView(async (page, view) => {
  const violations = await axeViolations(page, view);
  if (SHOTS.includes(view.page)) {
    await shoot(page, `${view.palette}-${view.scheme}-${view.width}-${view.page}`, { fullPage: true });
  }
  expect(violations).toEqual([]);
}, 'axe');
