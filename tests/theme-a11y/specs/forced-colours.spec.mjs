// Forced colours (Windows High Contrast): focus is still visible, and every
// button and field keeps an edge (`expectEdged`).
import { expectEdged, focusVisible } from './checks.mjs';
import { eachView, palettes, shoot } from './demo.mjs';

eachView(async (page, view) => {
  await page.emulateMedia({ forcedColors: 'active' });
  await focusVisible(page);
  // For the contact sheet: a link and then a button focused by the keyboard.
  if (view.page === 'login' && view.width === 1440 && view.palette === palettes[0]) {
    await page.focus('#remember_me');
    for (const control of ['link', 'button']) {
      await page.keyboard.press('Tab');
      await shoot(page, `forced-colours-${view.scheme}-${control}`);
    }
  }
  await expectEdged(page);
}, 'forced colours');
