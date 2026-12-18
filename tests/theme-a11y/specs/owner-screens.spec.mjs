// The owner's screens (docs/design/themes.md, "Picking and customising"): the
// gallery and the customise screen, with the theme's palettes and with your
// own colours, signed in as the family journal's owner, in both modes at both
// sizes; one run with the keyboard that changes a palette, picks an accent the
// kernel adjusts, saves and resets; and one that sets own colours the kernel
// adjusts, saves and switches back.
import { expect } from '@playwright/test';
import { axeViolations, expectEdged, focusVisible, keepsTextSpacing, reflows } from './checks.mjs';
import { jobSizes, open, palettes, shoot, test, theme, url, useSettings, viewed } from './demo.mjs';

const password = process.env.THEME_A11Y_PASSWORD;
const screens = [
  ['gallery', '/admin/appearance', '.theme-card'],
  ['customise', `/admin/appearance/customise?theme=${theme}`, 'form.customise'],
  ['own-colours', `/admin/appearance/customise?theme=${theme}`, 'form.customise', chooseOwn],
];

async function chooseOwn(page) {
  await page.getByRole('radio', { name: 'Your own colours' }).check();
  await expect(page.locator('.own-colours')).toBeVisible();
}

// Signed in from inside the page: only the browser resolves *.demo.test. Once
// for the file, as the login is rate limited; a test takes the cookies.
let owner;
async function signIn(page) {
  if (owner) {
    await page.context().addCookies(owner);
    return;
  }
  await page.goto(url('family', '/user/login'));
  const status = await page.evaluate(
    async ([username, pass]) =>
      (
        await fetch('/user/login/json', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ username, password: pass }),
        })
      ).status,
    ['marta', password],
  );
  expect(status, 'the owner signs in').toBe(200);
  owner = await page.context().cookies();
}

test.describe('owner screens', () => {
  test.beforeAll(async () => {
    await useSettings({ palette: palettes[0] });
  });

  for (const [screen, path, shows, choose] of screens) {
    for (const scheme of ['light', 'dark']) {
      for (const size of jobSizes) {
        test(`${screen}, ${scheme}, ${size.width}`, async ({ page }) => {
          viewed({ check: 'owner screens', palette: palettes[0], scheme, width: size.width, page: screen });
          await page.emulateMedia({ colorScheme: scheme });
          await page.setViewportSize(size);
          await signIn(page);
          await open(page, url('family', path), shows);
          if (choose) await choose(page);
          expect(await axeViolations(page, { check: 'axe', palette: palettes[0], scheme, width: size.width, page: screen })).toEqual([]);
          await reflows(page);
          await focusVisible(page);
          await keepsTextSpacing(page);
          await shoot(page, `owner-${screen}-${scheme}-${size.width}`, { fullPage: true });
          await page.emulateMedia({ colorScheme: scheme, forcedColors: 'active' });
          await expectEdged(page);
        });
      }
    }
  }

  test('the action bar stays in view while the page scrolls at 390', async ({ page }) => {
    await page.setViewportSize(jobSizes[0]);
    await signIn(page);
    await open(page, url('family', screens[1][1]), 'form.customise');
    await page.mouse.wheel(0, 600);
    const bar = page.locator('.action-bar');
    await expect(bar).toBeInViewport({ ratio: 1 });
  });

  // Every step is a key press or a field fill; no pointer.
  test('by keyboard: change the palette, pick an accent that is adjusted, save, reset', async ({ page }) => {
    test.skip(palettes.length < 2, 'the theme has one palette');
    await signIn(page);
    await open(page, url('family', screens[1][1]), 'form.customise');
    const status = page.locator('#appearance-status');
    await expect(status).toBeEmpty();

    await page.getByRole('radio', { name: new RegExp(palettes[0], 'i') }).focus();
    await page.keyboard.press('ArrowDown');
    await expect(page.getByRole('radio', { checked: true }).first()).toBeFocused();
    // Changing a palette announces nothing: the accent is still the palette's own.
    await expect(status).toBeEmpty();

    await page.getByRole('radio', { name: /^Your own colour / }).focus();
    await page.keyboard.press('Space');
    await page.locator('input[name=accent_custom]').fill('#ffee00');
    await expect(status).toContainText('so the page shows');
    await expect(page.locator('.accent-compare__row code')).toHaveCount(2);

    await page.getByRole('button', { name: /^Save/ }).first().focus();
    await page.keyboard.press('Enter');
    await expect(status).toHaveText(/saved|in use/);

    await page.getByRole('link', { name: 'Reset to theme defaults' }).focus();
    await page.keyboard.press('Enter');
    await page.getByRole('button', { name: 'Yes, reset' }).focus();
    await page.keyboard.press('Enter');
    await expect(status).toHaveText(/back/);
  });

  test('by keyboard: choose your own colours, see one adjusted, save, switch back', async ({ page }) => {
    await signIn(page);
    await open(page, url('family', screens[1][1]), 'form.customise');
    const status = page.locator('#appearance-status');
    await expect(status).toBeEmpty();

    await page.getByRole('radio', { name: "The theme's palettes" }).focus();
    await page.keyboard.press('ArrowDown');
    await expect(page.getByRole('radio', { name: 'Your own colours' })).toBeChecked();
    await page.keyboard.press('Tab');
    const pageColour = page.locator('input[name=own_page]');
    await expect(pageColour).toBeFocused();
    await pageColour.fill('#ffb3c6');
    await page.keyboard.press('Tab');
    await page.locator('input[name=own_text]').fill('#000000');
    await expect(status).toContainText('Your page colour was lightened');
    const adjusted = page.locator('.accent-compare__row', { has: page.locator('strong', { hasText: /^Page$/ }) });
    await expect(adjusted.locator('code')).toHaveCount(2);
    await expect(adjusted.locator('code').first()).toHaveText('#ffb3c6');

    await page.getByRole('button', { name: /^Save/ }).first().focus();
    await page.keyboard.press('Enter');
    await expect(status).toHaveText(/saved|in use/);
    await expect(page.getByRole('radio', { name: 'Your own colours' })).toBeChecked();

    await page.getByRole('radio', { name: 'Your own colours' }).focus();
    await page.keyboard.press('ArrowUp');
    await expect(page.getByRole('radio', { name: "The theme's palettes" })).toBeChecked();
    await expect(page.locator('.own-colours')).toBeHidden();
    await page.getByRole('button', { name: /^Save/ }).first().focus();
    await page.keyboard.press('Enter');
    await expect(status).toHaveText(/saved|in use/);
    await expect(page.getByRole('radio', { name: "The theme's palettes" })).toBeChecked();
  });

  test.afterAll(async () => {
    await useSettings({ palette: palettes[0] });
  });
});
