// WCAG 1.4.1: colour is never the only signal (`expectMarked`), on every
// page, with the front page's menu marking where the reader is, and on the
// register form submitted invalid (answered in words the page did not show
// before) and then valid (answered with its success notice).
import { expect } from '@playwright/test';
import { expectMarked } from './checks.mjs';
import { eachView, palettes, shoot } from './demo.mjs';

// The words the page shows in its messages that it did not show before
// `act`.
async function newWords(page, act) {
  const said = () =>
    page.locator('main :is([role="alert"], [role="status"], .message, .notice)').evaluateAll((all) =>
      all.filter((el) => el.checkVisibility()).map((el) => el.innerText.trim()).filter(Boolean));
  const before = await said();
  await act();
  return (await said()).filter((text) => !before.includes(text));
}

eachView(async (page, view) => {
  await expectMarked(page);
  if (view.page === 'front') await expect(page.locator('nav a[aria-current="page"]'), 'the current menu link').not.toHaveCount(0);
  // For the contact sheet: the post's text as a reader without green cones
  // sees it, its link told apart by the underline.
  if (view.page === 'thread' && view.width === 1440 && view.palette === palettes[0]) {
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Emulation.setEmulatedVisionDeficiency', { type: 'deuteranopia' });
    await page.getByRole('link', { name: 'the fig tree' }).scrollIntoViewIfNeeded();
    await shoot(page, `deuteranopia-${view.scheme}`);
    await cdp.send('Emulation.setEmulatedVisionDeficiency', { type: 'none' });
  }
  if (view.page !== 'register') return;
  const user = `colour${Date.now()}${Math.floor(Math.random() * 1e6)}`;
  const submit = async (confirm) => {
    await page.fill('#password', 'colour-check-only');
    await page.fill('#confirm_password', confirm);
    await page.click('#op');
    await page.waitForLoadState();
  };
  await page.fill('#username', user);
  await page.fill('#mail', `${user}@example.com`);
  expect(await newWords(page, () => submit('something-else-entirely')), 'an invalid submission says why').not.toEqual([]);
  await expectMarked(page);
  await submit('colour-check-only');
  await expect(page.locator('main .notice--ok'), 'a valid submission says so').toHaveText(/\p{L}/u);
}, 'colour not alone');
