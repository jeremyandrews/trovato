// One-off capture for B306: the 404 log report and settings, the redirect
// add form prefilled from a report row, cloning an item, and a type with no
// standalone page. Not part of `npm test` or `npm run screenshots`; run by
// hand against a running site already seeded with real items, a translation,
// and 20+ recorded 404 hits with referrers (some repeated):
//
//   node b306-screenshots.mjs
//
// Needs ADMIN_A11Y_BASE (default http://localhost:3199), ADMIN_A11Y_USER
// and ADMIN_A11Y_PASSWORD.
import { chromium } from 'playwright';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const USER = process.env.ADMIN_A11Y_USER || 'gen_admin';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD || 'b306-screens-pass1';
const OUT = '../../docs/screenshots/B306';

async function main() {
  const browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });

  // Sign in.
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', USER);
  await page.fill('#password', PASSWORD);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);

  // 1. The 404 report, with entries, most frequent first.
  await page.goto(`${BASE}/admin/reports/page-not-found`);
  await page.screenshot({ path: `${OUT}/01-page-not-found-report.png` });
  console.log('Saved 01-page-not-found-report.png');

  // 2. The redirect add form, prefilled from the report's top row.
  const createRedirectLink = page.locator('a:has-text("Create redirect")').first();
  const href = await createRedirectLink.getAttribute('href');
  await page.goto(`${BASE}${href}`);
  await page.screenshot({ path: `${OUT}/02-redirect-add-prefilled.png` });
  console.log('Saved 02-redirect-add-prefilled.png');

  // 3. The 404 log's settings form.
  await page.goto(`${BASE}/admin/reports/page-not-found/settings`);
  await page.screenshot({ path: `${OUT}/03-page-not-found-settings.png` });
  console.log('Saved 03-page-not-found-settings.png');

  // 4. Clone confirmation: find the seeded page item (title, body, image and
  // page builder content, a translation) on the content list and open its
  // clone screen.
  await page.goto(`${BASE}/admin/content`);
  const cloneLink = page.locator('tr:has-text("WasmCon 2027 Conference Hall") a[href$="/clone"]').first();
  const cloneHref = await cloneLink.getAttribute('href');
  const seedItemId = cloneHref.match(/\/admin\/content\/([^/]+)\/clone/)[1];
  const seedItemPath = `/item/${seedItemId}`;
  await page.goto(`${BASE}${cloneHref}`);
  await page.screenshot({ path: `${OUT}/04-clone-confirmation.png` });
  console.log('Saved 04-clone-confirmation.png');

  // 5. Submit the clone, land on the resulting draft's edit form.
  await Promise.all([
    page.waitForURL((u) => u.pathname.includes('/edit')),
    page.click('#clone_content_form [type=submit]'),
  ]);
  await page.screenshot({ path: `${OUT}/05-clone-draft-edit-form.png`, fullPage: true });
  console.log('Saved 05-clone-draft-edit-form.png');

  // 6. A content type's edit form with "Items of this type have their own
  // page" unchecked, and save it so the next shot has a live no-page item.
  await page.goto(`${BASE}/admin/structure/types/page/edit`);
  await page.uncheck('#has_page');
  await page.locator('#has_page').scrollIntoViewIfNeeded();
  await page.screenshot({ path: `${OUT}/06-content-type-form-has-page-off.png`, fullPage: true });
  console.log('Saved 06-content-type-form-has-page-off.png');
  await Promise.all([
    page.waitForURL((u) => u.pathname === '/admin/structure/types'),
    page.click('form#content_type_form [type=submit]'),
  ]);

  // 7. An admin viewing a now-no-page item's own front-end address: the
  // warning notice (a visitor would get "Page not found" at the same URL).
  await page.goto(`${BASE}${seedItemPath}`);
  await page.screenshot({ path: `${OUT}/07-admin-views-no-page-item-notice.png`, fullPage: true });
  console.log('Saved 07-admin-views-no-page-item-notice.png');

  // Turn the setting back on, so the seeded site is left in its normal state.
  await page.goto(`${BASE}/admin/structure/types/page/edit`);
  await page.check('#has_page');
  await Promise.all([
    page.waitForURL((u) => u.pathname === '/admin/structure/types'),
    page.click('form#content_type_form [type=submit]'),
  ]);

  // 8. A full-page shot: the content list, scrolled content included.
  await page.goto(`${BASE}/admin/content`);
  await page.screenshot({ path: `${OUT}/08-full-page-content-list.png`, fullPage: true });
  console.log('Saved 08-full-page-content-list.png');

  await browser.close();
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
