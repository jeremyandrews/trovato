// Screenshots for B317a: the human check widget on a public form, and the
// refusal beside it after a submission with no token. Against a running kernel
// with SLOT_FORM_HUMAN_CHECK=plugin:test_human_check and open registration.
// The fixture's script origin does not exist, so the browser is answered with a
// stand in that fills the element the way a vendor's widget would; the page's
// own policy still has to allow it to run. Runs axe on every page shown. Not
// part of `npm test`; run by hand:
//
//   B317A_BASE=http://localhost:3917 B317A_ITEM=<item id> node b317a-screenshots.mjs
//
// Screenshots go to docs/screenshots/B317a/, or B317A_OUT.
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const BASE = process.env.B317A_BASE || 'http://localhost:3917';
const ITEM = process.env.B317A_ITEM || '';
const OUT = process.env.B317A_OUT || fileURLToPath(new URL('../../docs/screenshots/B317a/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];

// What a vendor's script does: draw its challenge into the element. CSSOM, not
// a style attribute, so the page's style-src allows it.
const STAND_IN = `
document.querySelectorAll('.test-human-check').forEach((el) => {
  el.textContent = 'Fixture challenge: verify you are human';
  el.style.border = '2px solid #1a5fb4';
  el.style.padding = '0.75rem';
  el.style.maxWidth = '22rem';
  el.style.borderRadius = '4px';
});`;

async function axe(page, name) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  const grave = results.violations.filter((v) => v.impact === 'serious' || v.impact === 'critical');
  console.log(`${name}: ${results.violations.length} violations, ${grave.length} serious or critical`);
  for (const v of results.violations) {
    console.log(`  ${v.impact} ${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  return grave.length;
}

async function where(page) {
  return page.evaluate(() => {
    const form = document.querySelector('form#user_register');
    const widget = form?.querySelector('.form-item--human-check');
    const button = form?.querySelector('[type=submit]');
    const error = widget?.querySelector('.form-item__error');
    return {
      inForm: Boolean(widget),
      aboveButton: Boolean(widget && button && widget.compareDocumentPosition(button) & Node.DOCUMENT_POSITION_FOLLOWING),
      refusal: error ? error.textContent.trim() : null,
      refusalVisible: Boolean(error && error.getBoundingClientRect().height > 0),
    };
  });
}

mkdirSync(OUT, { recursive: true });
const browser = await chromium.launch();
const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
const page = await context.newPage();
await page.route('https://challenge.human-check.test/**', (route) =>
  route.fulfill({ status: 200, contentType: 'text/javascript', body: STAND_IN }),
);
const blocked = [];
page.on('console', (m) => {
  if (/Content Security Policy/i.test(m.text())) blocked.push(m.text());
});
let grave = 0;

if (ITEM) {
  await page.goto(`${BASE}/item/${ITEM}`);
  const hasForm = await page.locator('form#comment_form').count();
  console.log(`anonymous item page: comment form ${hasForm ? 'present' : 'absent (comments need a signed in viewer)'}`);
  grave += await axe(page, 'anonymous item page');
  await page.screenshot({ path: `${OUT}/anonymous-item-page.png`, fullPage: true });
}

await page.goto(`${BASE}/user/register`);
await page.waitForFunction(() => document.querySelector('.test-human-check')?.textContent.length > 0);
console.log('register, widget:', JSON.stringify(await where(page)));
grave += await axe(page, 'register form with the widget');
await page.locator('form#user_register').screenshot({ path: `${OUT}/register-widget.png` });
await page.screenshot({ path: `${OUT}/register-full-page.png`, fullPage: true });

await page.fill('#username', `b317a${Date.now()}`);
await page.fill('#mail', `b317a${Date.now()}@example.com`);
await page.fill('#password', 'B317a-Password-123!');
const confirm = page.locator('#confirm_password');
if (await confirm.count()) await confirm.fill('B317a-Password-123!');
await Promise.all([page.waitForLoadState('load'), page.locator('form#user_register [type=submit]').first().click()]);
await page.waitForFunction(() => document.querySelector('.test-human-check')?.textContent.length > 0);
console.log('register, refused:', JSON.stringify(await where(page)));
grave += await axe(page, 'register form refused');
await page.locator('form#user_register').screenshot({ path: `${OUT}/register-refused.png` });

console.log(`policy refusals in the console: ${blocked.length}`);
for (const b of blocked) console.log(`  ${b}`);
await browser.close();
if (grave > 0) process.exit(1);
