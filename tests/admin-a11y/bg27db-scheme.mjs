// BG27db: a blog whose theme has palettes follows the reader's colour scheme
// (docs/design/themes.md, "Light and dark (part (d))"). Not part of `npm
// test`; run by hand against a site whose default blog draws with the
// fixtures/bg27db/themes/marina theme (THEMES_DIR), its owner scheme stored
// as `scheme` in `theme_settings.marina`, seeded with `trovato generate`:
//
//   BG27DB_OWNER=device BG27DB_POST=/item/<id> node bg27db-scheme.mjs
//
// once per owner scheme (device, light, dark). It checks, and any failure
// fails the run:
//
//   (a) owner scheme against the reader's choice (none stored, light, dark,
//       device) on a light and a dark device: the page colour and the
//       root's color-scheme;
//   (b) with a stored choice, data-scheme is on <html> before the body
//       exists, so before first paint;
//   (c) with JavaScript off the control stays hidden, no data-scheme is
//       set, and the page follows the owner's scheme or the device;
//   (d) with JavaScript on the control is shown, and choosing Dark stores
//       the choice and shows dark.
//
// BG27DB_SHOTS=<dir> also writes the screenshots: the front page and the
// post in light and dark, and the footer control with "Dark" chosen.
// BG27DB_STOCK=<file> instead writes only the front page, for comparing a
// stock site before and after the change.
import { chromium } from 'playwright';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3227';
const OWNER = process.env.BG27DB_OWNER || 'device';
const POST = process.env.BG27DB_POST;
const SHOTS = process.env.BG27DB_SHOTS;
const STOCK = process.env.BG27DB_STOCK;
const PALETTE = process.env.BG27DB_PALETTE || 'bonaccia';

// Each fixture palette's --page, as Chromium computes the body background.
const PAGE = {
  bonaccia: { light: 'oklch(0.985 0.005 230)', dark: 'oklch(0.21 0.015 240)' },
  burrasca: { light: 'oklch(0.98 0.008 80)', dark: 'oklch(0.2 0.012 50)' },
};

const browser = await chromium.launch();
let failures = 0;

function check(ok, message) {
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${message}`);
  if (!ok) failures += 1;
}

async function open(path, { device, chosen = null, javaScriptEnabled = true }) {
  const context = await browser.newContext({
    colorScheme: device,
    javaScriptEnabled,
    viewport: { width: 1280, height: 900 },
  });
  await context.addInitScript((chosen) => {
    if (chosen) localStorage.setItem('trovato-scheme', chosen);
    // What <html> carries when the body first exists, before any paint.
    new MutationObserver((_, observer) => {
      if (document.body) {
        window.schemeAtBody = document.documentElement.getAttribute('data-scheme');
        observer.disconnect();
      }
    }).observe(document, { childList: true, subtree: true });
  }, chosen);
  const page = await context.newPage();
  await page.goto(BASE + path);
  return { context, page };
}

async function shown(page) {
  return page.evaluate(() => ({
    background: getComputedStyle(document.body).backgroundColor,
    colorScheme: getComputedStyle(document.documentElement).colorScheme,
    attribute: document.documentElement.getAttribute('data-scheme'),
    atBody: window.schemeAtBody ?? null,
  }));
}

function expected(chosen, device) {
  if (chosen === 'light' || chosen === 'dark') return chosen;
  if (chosen === null && OWNER !== 'device') return OWNER;
  return device;
}

if (STOCK) {
  const { context, page } = await open('/', { device: 'light' });
  await page.screenshot({ path: STOCK, fullPage: true });
  console.log(`wrote ${STOCK}`);
  await context.close();
} else {
  // (a) and (b)
  for (const chosen of [null, 'light', 'dark', 'device']) {
    for (const device of ['light', 'dark']) {
      const { context, page } = await open('/', { device, chosen });
      const got = await shown(page);
      const want = expected(chosen, device);
      const used = got.colorScheme === 'light dark' ? device : got.colorScheme;
      const at = `owner ${OWNER}, chosen ${chosen}, device ${device}`;
      check(got.background === PAGE[PALETTE][want], `${at}: page ${got.background}, want ${want}`);
      check(used === want, `${at}: color-scheme ${got.colorScheme}`);
      check(got.atBody === chosen, `${at}: data-scheme before the body ${got.atBody}`);
      const radio = await page.locator('.scheme-choice input:checked').getAttribute('value');
      check(radio === (chosen ?? OWNER), `${at}: radio ${radio} checked`);
      await context.close();
    }
  }
  // (c)
  for (const device of ['light', 'dark']) {
    const { context, page } = await open('/', { device, javaScriptEnabled: false });
    const got = await shown(page);
    const want = OWNER === 'device' ? device : OWNER;
    const at = `scripts off, owner ${OWNER}, device ${device}`;
    check(await page.locator('.scheme-choice').isHidden(), `${at}: control hidden`);
    check(got.attribute === null, `${at}: no data-scheme`);
    check(got.background === PAGE[PALETTE][want], `${at}: page ${got.background}, want ${want}`);
    await context.close();
  }
  // (d) the control: shown with scripts on, and choosing Dark stores the
  // choice and shows dark.
  {
    const { context, page } = await open('/', { device: 'light' });
    check(await page.locator('.scheme-choice').isVisible(), `owner ${OWNER}: control shown`);
    // Light first: on a blog fixed to dark, Dark is already checked and
    // checking it again changes nothing.
    await page.getByRole('radio', { name: 'Light' }).check();
    await page.getByRole('radio', { name: 'Dark' }).check();
    const stored = await page.evaluate(() => localStorage.getItem('trovato-scheme'));
    check(stored === 'dark', `choosing Dark stores ${stored}`);
    check((await shown(page)).background === PAGE[PALETTE].dark, 'choosing Dark shows dark');
    if (SHOTS) {
      const file = `${SHOTS}/${PALETTE}-control-dark.png`;
      await page.locator('.scheme-choice').screenshot({ path: file });
      console.log(`wrote ${file}`);
    }
    await context.close();
  }
  if (SHOTS) {
    for (const [name, path] of [['front', '/'], ['post', POST]]) {
      if (!path) continue;
      for (const mode of ['light', 'dark']) {
        const { context, page } = await open(path, { device: 'light', chosen: mode });
        const file = `${SHOTS}/${PALETTE}-${name}-${mode}.png`;
        await page.screenshot({ path: file, fullPage: true });
        console.log(`wrote ${file}`);
        await context.close();
      }
    }
  }
}

await browser.close();
console.log(failures ? `${failures} failed` : 'all passed');
process.exit(failures ? 1 : 0);
