// BG27j: the logo, dark mode logo, header image and favicon in a browser, from
// the Appearance page to the front page (docs/design/themes.md, "Part (j):
// what this run built"). The site wears Bolina for the checks, which has a
// photo header and a dark mode, and its own theme again after.
//
// The site is shared by every spec, so the checks run in one project, in
// order, and leave no image behind. Each check puts up what it needs, so any
// one runs alone. A site that already has images on Bolina is left as it is:
// taking one out deletes it, so the checks stop and say so.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { deflateSync, crc32 } from 'node:zlib';

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const PAGE = '/admin/appearance';
const SLOTS = ['logo', 'logo_dark', 'header_image', 'favicon'];
let worn;
// The images on the site are these checks' own.
let ours = false;

test.describe.configure({ mode: 'serial' });

/** A PNG of one colour. */
function png(width, height, [r, g, b]) {
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data]);
    const out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length, 0);
    body.copy(out, 4);
    out.writeUInt32BE(crc32(body), body.length + 4);
    return out;
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width, 0);
  head.writeUInt32BE(height, 4);
  head.set([8, 2, 0, 0, 0], 8);
  const row = Buffer.concat([Buffer.from([0]), Buffer.alloc(width * 3, Buffer.from([r, g, b]))]);
  const rows = Buffer.concat(Array(height).fill(row));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', head),
    chunk('IDAT', deflateSync(rows)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

const upload = (name, buffer, mimeType = 'image/png') => ({ name, mimeType, buffer });
const form = (page) => page.locator('#theme_images_form');

async function save(page) {
  const [response] = await Promise.all([
    page.waitForResponse((r) => r.request().method() === 'POST' && r.url().endsWith('/admin/appearance/images')),
    form(page).getByRole('button', { name: 'Save images' }).click(),
  ]);
  await page.waitForLoadState('load');
  return response.status();
}

async function wear(page, theme) {
  await page.goto(PAGE);
  const button = page.locator(`[data-theme="${theme}"] form button`);
  if ((await button.count()) === 0) return;
  await Promise.all([page.waitForURL(/said=used/), button.click()]);
}

/** All four images are up, uploading them when they are not. */
async function fill(page) {
  await page.goto(PAGE);
  if ((await form(page).locator('.theme-image__shown').count()) === SLOTS.length) return;
  await form(page).locator('#logo').setInputFiles(upload('logo.png', png(800, 160, [20, 60, 120])));
  await form(page).getByLabel('Logo alternative text', { exact: true }).fill('Harbour Books');
  await form(page).locator('#logo_dark').setInputFiles(upload('night.png', png(800, 160, [230, 220, 200])));
  await form(page).getByLabel('Dark mode logo alternative text').fill('Harbour Books');
  await form(page).locator('#header_image').setInputFiles(upload('bay.png', png(1500, 700, [90, 130, 160])));
  await form(page).getByLabel('Header image alternative text').fill('The bay at dusk');
  await form(page).locator('#favicon').setInputFiles(upload('icon.png', png(64, 64, [20, 60, 120])));
  expect(await save(page)).toBe(303);
}

async function takeOutAll(page) {
  await page.goto(PAGE);
  const boxes = form(page).locator('input[name$="_remove"]');
  const count = await boxes.count();
  for (let i = 0; i < count; i++) await boxes.nth(i).check();
  if (count > 0) expect(await save(page)).toBe(303);
}

/** The front page as a visitor who is not signed in sees it. */
async function visit(browser, info, colorScheme, body, width = 1280) {
  const context = await browser.newContext({
    baseURL: info.project.use.baseURL,
    storageState: { cookies: [], origins: [] },
    colorScheme,
    viewport: { width, height: 900 },
  });
  const page = await context.newPage();
  await page.goto('/', { waitUntil: 'networkidle' });
  await body(page);
  await context.close();
}

async function expectNoAxeViolations(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  const found = results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  expect(found, `${label}: axe violations`).toEqual([]);
}

test.beforeEach(({}, info) => {
  test.skip(info.project.name !== 'light', 'changes the site, so checked once');
});

test.beforeAll(async ({ browser }, info) => {
  if (info.project.name !== 'light') return;
  const page = await browser.newPage({ storageState: '.auth/admin.json', baseURL: info.project.use.baseURL });
  await page.goto(PAGE);
  worn = await page.locator('.theme-card--default').getAttribute('data-theme');
  await wear(page, 'bolina');
  await page.goto(PAGE);
  const there = await form(page).locator('.theme-image__shown').count();
  ours = there === 0;
  await page.close();
  expect(there, 'Bolina already has images on this site, which these checks would delete').toBe(0);
});

test.afterAll(async ({ browser }, info) => {
  if (info.project.name !== 'light' || !worn) return;
  const page = await browser.newPage({ storageState: '.auth/admin.json', baseURL: info.project.use.baseURL });
  if (ours) await takeOutAll(page);
  await wear(page, worn);
  await page.close();
});

test('a refused image says why at its control and keeps what was typed', async ({ page }) => {
  await page.goto(PAGE);
  await form(page).locator('#logo').setInputFiles(upload('logo.png', png(400, 160, [20, 60, 120])));
  await form(page).locator('#favicon').setInputFiles(upload('icon.png', png(64, 48, [20, 60, 120])));
  await form(page).getByLabel('Dark mode logo alternative text').fill('Kept words');
  expect(await save(page)).toBe(422);
  // The summary takes focus and links to each control.
  const summary = form(page).locator('.error-summary');
  await expect(summary).toBeFocused();
  await expect(summary.getByRole('link')).toHaveCount(2);
  await expect(form(page).locator('#logo_alt')).toHaveAttribute('aria-invalid', 'true');
  await expect(form(page).locator('#favicon-error')).toContainText('square');
  await expect(form(page).locator('#logo_dark_alt')).toHaveValue('Kept words');
  await summary.getByRole('link').first().click();
  await expect(form(page).locator('#logo_alt')).toBeFocused();
  await expectNoAxeViolations(page, 'the refused form');
});

test('all four are uploaded with their words and shown on the page', async ({ page }) => {
  await fill(page);
  await expect(page.locator('.messages, [role=status]').filter({ hasText: 'The images were saved.' }).first()).toBeVisible();
  for (const slot of SLOTS) {
    const shown = form(page).locator(`.theme-image__shown--${slot}`);
    await expect(shown).toBeVisible();
    expect(await shown.evaluate((i) => i.complete && i.naturalWidth > 0), slot).toBe(true);
  }
  await expect(form(page).locator('#logo_alt')).toHaveValue('Harbour Books');
  await expectNoAxeViolations(page, 'the filled form');
});

test('a visitor sees the logo of their mode inside its box, and nothing over the header image', async ({ page: owner, browser }, info) => {
  await fill(owner);
  for (const scheme of ['light', 'dark']) {
    await visit(browser, info, scheme, async (page) => {
      const other = scheme === 'light' ? 'dark' : 'light';
      await expect(page.locator(`header img.site-logo--${scheme}`)).toBeVisible();
      await expect(page.locator(`header img.site-logo--${other}`)).toBeHidden();
      const logo = await page.locator(`header img.site-logo--${scheme}`).boundingBox();
      expect(logo.height).toBeLessThanOrEqual(48.5);
      expect(logo.width).toBeLessThanOrEqual(256.5);
      expect(logo.width / logo.height, 'keeps its shape').toBeCloseTo(5, 1);
      await expect(page.getByRole('link', { name: 'Harbour Books' }).first()).toBeVisible();

      const photo = page.getByRole('img', { name: 'The bay at dusk' });
      await expect(photo).toBeVisible();
      const covered = await photo.evaluate((img) => {
        const box = img.getBoundingClientRect();
        const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
        const over = [];
        while (walk.nextNode()) {
          if (!walk.currentNode.textContent.trim()) continue;
          const range = document.createRange();
          range.selectNodeContents(walk.currentNode);
          for (const r of range.getClientRects()) {
            const hidden = r.width <= 1 || r.height <= 1 || r.right <= 0 || r.bottom <= 0;
            if (!hidden && r.left < box.right && r.right > box.left && r.top < box.bottom - 0.5 && r.bottom > box.top + 0.5) {
              over.push(walk.currentNode.textContent.trim());
            }
          }
        }
        return over;
      });
      expect(covered, 'text over the header image').toEqual([]);
      const box = await photo.boundingBox();
      expect(box.height).toBeLessThanOrEqual(900 * 0.4 + 0.5);
      await expect(page.locator('link[rel=icon]')).toHaveCount(1);
      await expectNoAxeViolations(page, `the front page in ${scheme} mode`);
    });
  }
  // On a phone the logo is smaller and nothing scrolls sideways.
  await visit(browser, info, 'light', async (page) => {
    const logo = await page.locator('header img.site-logo--light').boundingBox();
    expect(logo.height).toBeLessThanOrEqual(36.5);
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    expect(overflow).toBeLessThanOrEqual(0);
  }, 320);
});

test('without a dark mode logo, dark mode shows the name as text', async ({ page, browser }, info) => {
  await fill(page);
  await form(page).getByLabel('Remove the dark mode logo').check();
  expect(await save(page)).toBe(303);
  await visit(browser, info, 'dark', async (visitor) => {
    await expect(visitor.locator('header img.site-logo--light')).toBeHidden();
    await expect(visitor.locator('header .site-logo__text')).toBeVisible();
    await expectNoAxeViolations(visitor, 'the name in dark mode');
  });
  await visit(browser, info, 'light', async (visitor) => {
    await expect(visitor.locator('header img.site-logo--light')).toBeVisible();
    await expect(visitor.locator('header .site-logo__text')).toBeHidden();
  });
});
