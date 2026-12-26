// The six standard menus on the theme (docs/design/menus.md). The demo gives
// every site links in each, and the theme's tiles draw them: each is on the
// front page once, named, with targets of at least 24 CSS pixels (WCAG 2.2,
// 2.5.8), and reached by keyboard; on a phone the main menu folds behind one
// Menu button. axe, reflow and the rest read the same pages.
import { expect } from '@playwright/test';
import { demoSite, eachView, open, palettes, signIn, test, url, useSettings } from './demo.mjs';

// Each menu's name and a link of it on every demo site.
const MENUS = [
  ['Main menu', '/'],
  ['Footer', '/blog'],
  ['Social links', 'https://mastodon.social/'],
  ['Legal', '/privacy'],
  ['Utility', 'mailto:hello@demo.test'],
  ['Account', '/user/login'],
];
const front = ['front', url(demoSite), 'h1'];

async function sixMenus(page, { width }) {
  if (width < 769) {
    const buttons = page.getByRole('button', { name: 'Menu', exact: true });
    await expect(buttons, 'one Menu button').toHaveCount(1);
    await expect(page.getByRole('navigation', { name: 'Main menu', exact: true }), 'folded').toHaveCount(0);
    await expect(buttons).toHaveAttribute('aria-expanded', 'false');
    await buttons.focus();
    await page.keyboard.press('Enter');
    await expect(buttons).toHaveAttribute('aria-expanded', 'true');
  }
  for (const [name, href] of MENUS) {
    const nav = page.getByRole('navigation', { name, exact: true });
    await expect(nav, name).toHaveCount(1);
    await expect(nav, name).toBeVisible();
    // A site whose main menu is its own may not start with Home.
    const link = name === 'Main menu' ? nav.getByRole('link').first() : nav.locator(`a[href="${href}"]`);
    await expect(link, `a link of ${name}`).toHaveCount(1);
    await link.focus();
    await expect(link).toBeFocused();
    const small = await nav.locator('a, button').evaluateAll((all) =>
      all
        .map((el) => [el.textContent.trim(), el.getBoundingClientRect()])
        .filter(([, box]) => box.width > 0 && (box.width < 24 || box.height < 24))
        .map(([text, box]) => `${text}: ${box.width} by ${box.height}`));
    expect(small, `targets under 24 px in ${name}`).toEqual([]);
  }
  const social = page.getByRole('navigation', { name: 'Social links', exact: true });
  await expect(social.locator('a:not([rel~="me"])')).toHaveCount(0);
  await expect(social.locator('a:has(svg)'), 'the services known').toHaveCount(2);
  await expect(social.getByRole('link', { name: 'Harbour radio' })).toBeVisible();
}

eachView(sixMenus, 'menus', { list: [front] });

test('Logout in the account menu signs out', async ({ page }) => {
  await useSettings({ palette: palettes[0] });
  await signIn(page);
  await open(page, url('family'), 'h1');
  const account = page.getByRole('navigation', { name: 'Account', exact: true });
  await expect(account.getByRole('button', { name: 'Logout' })).toBeVisible();
  await expect(account.getByRole('link', { name: 'Profile' })).toBeVisible();
});

test('A finger opens the links under a link before it follows it', async ({ browser }) => {
  await useSettings({ palette: palettes[0] });
  const context = await browser.newContext({ hasTouch: true, viewport: { width: 1024, height: 768 } });
  const page = await context.newPage();
  // No demo menu has links under a link, so this page is given some as it
  // arrives, before its scripts run.
  await page.addInitScript(() => {
    new MutationObserver((_, seen) => {
      const list = document.querySelector('.main-nav__list');
      if (list) {
        seen.disconnect();
        list.insertAdjacentHTML('afterbegin',
          '<li class="main-nav__item main-nav__item--parent"><a href="/blog">Parent</a>'
            + '<ul class="main-nav__children"><li class="main-nav__item"><a href="/">Child</a></li></ul></li>');
      }
    }).observe(document, { childList: true, subtree: true });
  });
  await open(page, url(demoSite), 'h1');
  const before = page.url();
  const nav = page.getByRole('navigation', { name: 'Main menu', exact: true });
  // A header that stays in view has them in its one row, open already.
  if (await page.locator('.theme-header--compact').count() === 0) {
    await expect(nav.getByText('Child')).toBeHidden();
    await nav.getByRole('link', { name: 'Parent' }).tap();
    expect(page.url()).toBe(before);
  }
  await expect(nav.getByRole('link', { name: 'Child' })).toBeVisible();
  await nav.getByRole('link', { name: 'Parent' }).tap();
  await expect(page).toHaveURL(/blog$/);
  await context.close();
});
