// Screenshots for B317b: Cloudflare Turnstile on the public forms, drawn by the
// real script with Cloudflare's published test keys, and the refusal when
// siteverify says no. Against a running kernel with trovato_captcha and
// trovato_contact enabled, open registration and a generated site. Runs axe on
// every page shown. Needs the network. Not part of `npm test`; run by hand, each
// step with the server as it says:
//
//   export B317B_BASE=http://localhost:3917 B317B_PASSWORD=<gen_admin's>
//   node b317b-screenshots.mjs keys 1x0000000000000000000000000000000AA
//   (restart with SLOT_FORM_HUMAN_CHECK=plugin:trovato_captcha)
//   node b317b-screenshots.mjs accepted
//   node b317b-screenshots.mjs keys 2x0000000000000000000000000000000AA
//   node b317b-screenshots.mjs refused
//
// Screenshots go to docs/screenshots/B317b/, or B317B_OUT.
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const BASE = process.env.B317B_BASE || 'http://localhost:3917';
const OUT = process.env.B317B_OUT || fileURLToPath(new URL('../../docs/screenshots/B317b/', import.meta.url));
const SITE_KEY = '1x00000000000000000000AA';
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const [step, secret] = process.argv.slice(2);

mkdirSync(OUT, { recursive: true });
const browser = await chromium.launch();
const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
const page = await context.newPage();

// What the page's own policy blocked, as the browser reports it to the page,
// and every console line that names the policy.
const blocked = [];
await page.exposeFunction('b317bBlocked', (what) => blocked.push(what));
await page.addInitScript(() => {
  if (window === window.top) {
    document.addEventListener('securitypolicyviolation', (e) =>
      window.b317bBlocked(`${e.effectiveDirective} ${e.blockedURI}`),
    );
  }
});
page.on('console', (m) => {
  if (/Content Security Policy/i.test(m.text())) blocked.push(`console: ${m.location().url}: ${m.text()}`);
});

let failed = false;
function check(what, ok, detail = '') {
  console.log(`${ok ? 'ok' : 'FAILED'}: ${what}${detail ? ` (${detail})` : ''}`);
  failed ||= !ok;
}

async function axe(name) {
  const { violations } = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  const grave = violations.filter((v) => v.impact === 'serious' || v.impact === 'critical');
  check(`axe, ${name}`, grave.length === 0, `${violations.length} violations, ${grave.length} serious or critical`);
  for (const v of violations) {
    console.log(`  ${v.impact} ${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
}

// Wait for Cloudflare's script to draw the widget and fill the token, then
// measure the widget against the form.
async function widget(form) {
  await page.waitForFunction(
    (id) => document.querySelector(`form#${id} [name="cf-turnstile-response"]`)?.value,
    form,
    { timeout: 60_000 },
  );
  // The token arrives before the frame has painted its result.
  await page.waitForTimeout(2000);
  const seen = await page.evaluate((id) => {
    const f = document.querySelector(`form#${id}`).getBoundingClientRect();
    const w = document.querySelector(`form#${id} .cf-turnstile`).getBoundingClientRect();
    return {
      width: Math.round(w.width),
      height: Math.round(w.height),
      inside: w.top >= f.top && w.bottom <= f.bottom && w.left >= f.left && w.right <= f.right,
    };
  }, form);
  const frames = page.frames().filter((f) => f.url().startsWith('https://challenges.cloudflare.com/'));
  check(`the widget is visible inside form#${form}`, seen.inside && seen.height > 0 && seen.width > 0, `${seen.width} by ${seen.height}`);
  check('its frame loaded from Cloudflare', frames.length > 0);
}

async function fillContact() {
  await page.fill('form#trovato_contact_message [name=name]', 'A visitor');
  await page.fill('form#trovato_contact_message [name=email]', 'visitor@example.com');
  await page.fill('form#trovato_contact_message [name=subject]', 'Opening hours');
  await page.fill('form#trovato_contact_message [name=message]', 'Are you open on Sunday?');
}

async function send(form) {
  await Promise.all([page.waitForEvent('load'), page.locator(`form#${form} [type=submit]`).first().click()]);
}

if (step === 'keys') {
  await page.goto(`${BASE}/user/login`);
  await page.fill('form#user_login [name=username]', 'gen_admin');
  await page.fill('form#user_login [name=password]', process.env.B317B_PASSWORD);
  await send('user_login');
  await page.goto(`${BASE}/admin/plugins/trovato_captcha/settings`);
  await page.fill('[name=turnstile_site_key]', SITE_KEY);
  await page.fill('[name=turnstile_secret_key]', secret);
  const submit = page.locator('form:has([name=turnstile_site_key]) [type=submit]').first();
  await Promise.all([page.waitForEvent('load'), submit.click()]);
  await page.goto(`${BASE}/admin/plugins/trovato_captcha/settings`);
  check('the site key is saved', (await page.inputValue('[name=turnstile_site_key]')) === SITE_KEY);
} else if (step === 'accepted') {
  await page.goto(`${BASE}/contact`);
  await widget('trovato_contact_message');
  await axe('contact form with the widget');
  await fillContact();
  await page.locator('form#trovato_contact_message').screenshot({ path: `${OUT}/contact-widget.png` });
  await send('trovato_contact_message');
  const text = await page.locator('main').innerText();
  // A site without mail says it could not send: past the check all the same.
  check('the always pass secret lets the message through the check', !/CAPTCHA|human check/i.test(text), text.replace(/\s+/g, ' ').slice(0, 120));

  await page.goto(`${BASE}/user/register`);
  await widget('user_register');
  await axe('registration form with the widget');
  await page.screenshot({ path: `${OUT}/register-full-page.png`, fullPage: true });
  const name = `b317b${Date.now()}`;
  await page.fill('#username', name);
  await page.fill('#mail', `${name}@example.com`);
  await page.fill('#password', 'B317b-Password-123!');
  await page.fill('#confirm_password', 'B317b-Password-123!');
  await send('user_register');
  check('and an account is created', (await page.locator('form#user_register').count()) === 0, page.url());
} else if (step === 'refused') {
  await page.goto(`${BASE}/contact`);
  await widget('trovato_contact_message');
  await fillContact();
  await send('trovato_contact_message');
  await widget('trovato_contact_message');
  const error = page.locator('form#trovato_contact_message .form-item--human-check .form-item__error');
  check('the refusal is beside the widget', await error.isVisible(), (await error.innerText()).trim());
  await axe('contact form refused');
  await page.locator('form#trovato_contact_message').screenshot({ path: `${OUT}/contact-refused.png` });
} else {
  throw new Error('say which step: keys <secret>, accepted or refused');
}

check('no Content Security Policy violation', blocked.length === 0, blocked.join('; '));
await browser.close();
if (failed) process.exit(1);
