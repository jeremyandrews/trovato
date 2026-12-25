// The owner's screens (docs/design/themes.md, "Picking and customising"): the
// gallery and the customise screen, with the theme's palettes, with your own
// colours and with every group open and the images' refusals shown, signed in
// as the family journal's owner, in both modes at both sizes; one run with the
// keyboard that changes a palette, picks an accent the kernel adjusts, saves
// and resets; one that sets own colours the kernel adjusts, saves and switches
// back; and one that changes a font, the text size, the post list and the
// header, saves and resets.
import { expect } from '@playwright/test';
import { axeViolations, expectEdged, focusVisible, keepsTextSpacing, reflows } from './checks.mjs';
import { codeFont, defaultFaces, fonts, jobSizes, open, palettes, shoot, signIn, structural, test, theme, url, useSettings, viewed } from './demo.mjs';

const screens = [
  ['gallery', '/admin/appearance', '.theme-card'],
  ['customise', `/admin/appearance/customise?theme=${theme}`, 'form.customise'],
  ['own-colours', `/admin/appearance/customise?theme=${theme}`, 'form.customise', chooseOwn],
  ['groups', `/admin/appearance/customise?theme=${theme}`, 'form.customise', openGroups],
];

async function chooseOwn(page) {
  await page.getByRole('radio', { name: 'Your own colours' }).check();
  await expect(page.locator('.own-colours')).toBeVisible();
}

// The screen's own Save, not the images form's.
const saveButton = (page) => page.getByRole('button', { name: /^Save( and use this theme)?$/ });

// Every disclosure open, and the images form as a refused save leaves it.
async function openGroups(page) {
  await page.getByRole('button', { name: 'Save images' }).waitFor();
  await page.locator('#logo').setInputFiles({ name: 'note.txt', mimeType: 'text/plain', buffer: Buffer.from('no image') });
  await page.getByRole('button', { name: 'Save images' }).click();
  await expect(page.locator('#appearance-status')).toContainText('Nothing was saved.');
  await expect(page.locator('#logo_alt')).toHaveAttribute('aria-invalid', 'true');
  for (const more of await page.locator('.customise-more').all()) await more.evaluate((details) => (details.open = true));
  for (const [name, values] of Object.entries(structural)) {
    await expect(page.locator(`input[name=${name}]`)).toHaveCount(values.length < 2 ? 0 : values.length);
  }
  await expect(page.locator('.look-pick')).not.toHaveCount(0);
  for (const pick of await page.locator('.look-pick').all()) await expect(pick).toHaveText(/\w/);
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

    await saveButton(page).focus();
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

    await saveButton(page).focus();
    await page.keyboard.press('Enter');
    await expect(status).toHaveText(/saved|in use/);
    await expect(page.getByRole('radio', { name: 'Your own colours' })).toBeChecked();

    await page.getByRole('radio', { name: 'Your own colours' }).focus();
    await page.keyboard.press('ArrowUp');
    await expect(page.getByRole('radio', { name: "The theme's palettes" })).toBeChecked();
    await expect(page.locator('.own-colours')).toBeHidden();
    await saveButton(page).focus();
    await page.keyboard.press('Enter');
    await expect(status).toHaveText(/saved|in use/);
    await expect(page.getByRole('radio', { name: "The theme's palettes" })).toBeChecked();
  });

  test('by keyboard: change a font, the text size, the post list and the header, save, reset', async ({ page }) => {
    await signIn(page);
    await open(page, url('family', screens[1][1]), 'form.customise');
    const status = page.locator('#appearance-status');
    const checked = (name) => page.locator(`input[name=${name}]:checked`);
    // The arrows move within a group of radio buttons and choose; from the
    // last to the first, so any default has a next.
    const next = async (name) => {
      const before = await checked(name).inputValue();
      await checked(name).focus();
      await page.keyboard.press('ArrowDown');
      await expect(checked(name)).toBeFocused();
      const after = await checked(name).inputValue();
      expect(after).not.toBe(before);
      return [name, after];
    };
    const chosen = [await next('text_size')];
    for (const name of ['post_list', 'header_style']) {
      if (structural[name]?.length > 1) chosen.push(await next(name));
    }
    // A pair that loads no web font fits every theme's budget.
    await page.locator('input[name=font_body][value=system-serif]').focus();
    await page.keyboard.press('Space');
    chosen.push(['font_body', 'system-serif']);
    await saveButton(page).focus();
    await page.keyboard.press('Enter');
    await expect(status).toHaveText(/saved|in use/);
    for (const [name, value] of chosen) await expect(checked(name)).toHaveValue(value);

    await page.getByRole('link', { name: 'Reset to theme defaults' }).focus();
    await page.keyboard.press('Enter');
    await page.getByRole('button', { name: 'Yes, reset' }).focus();
    await page.keyboard.press('Enter');
    await expect(status).toHaveText(/back/);
    await expect(checked('text_size')).toHaveValue('1');
    await expect(checked('font_body')).toHaveValue(defaultFaces.font_body);
  });

  test('by keyboard: a second web font moves code to the device, said in one sentence', async ({ page }) => {
    test.skip(!codeFont, 'the theme has no web font for code');
    await signIn(page);
    await open(page, url('family', screens[1][1]), 'form.customise');
    const status = page.locator('#appearance-status');
    const sentence = "Code now uses your device's monospace font, so the page still loads only two fonts.";
    await page.locator('.customise-more summary', { hasText: 'Heading font' }).focus();
    await page.keyboard.press('Enter');
    const other = fonts.find((font) => !font.startsWith('system-') && font !== defaultFaces.font_body);
    await page.locator(`input[name=font_heading][value="${other}"]`).focus();
    await page.keyboard.press('Space');
    await expect(status).toHaveText(sentence);
    await saveButton(page).focus();
    await page.keyboard.press('Enter');
    await expect(status).toHaveText(/(saved|in use)\. Code now uses/);
    await expect(page.getByRole('group', { name: 'Body font' })).toBeVisible();
  });

  test.afterAll(async () => {
    await useSettings({ palette: palettes[0] });
  });
});
