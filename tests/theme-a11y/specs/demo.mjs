// What every spec shares: the theme under test, its palettes and budget,
// the demo pages, and switching the demo sites' settings.
import { test as base, expect } from '@playwright/test';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { get } from 'node:http';
import { appendFileSync, cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { chainOf, demoSiteOf, inheritedIn, list, table, value } from './manifest.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '../../..');
export const results = join(root, 'tests/theme-a11y/test-results');

export const theme = process.env.THEME || 'foglio';
// The theme's manifest and its bases', found as the kernel finds them:
// every THEMES_DIR entry (the platform's path separator, relative to the
// repository), a later entry's theme replacing an earlier one's.
const dirs = (process.env.THEMES_DIR || 'themes')
  .split(delimiter)
  .filter(Boolean)
  .map((dir) => resolve(root, dir));
const themeChain = chainOf(theme, dirs);
const chain = themeChain.map(({ text }) => text);
// The theme and each base it inherits from, by name.
export const lineage = themeChain.map(({ name }) => name);
const inherited = inheritedIn(themeChain);

// A base's palettes first, then each child's additions.
export const palettes = process.env.THEME_PALETTES?.split(',') ?? (theme === 'stock' ? ['stock'] : undefined) ??
  [...chain].reverse().flatMap((text) =>
    [...text.matchAll(/^\[\[palettes\]\]\nid = "([a-z0-9_-]+)"/gm)].map((m) => m[1]));
if (palettes.length === 0) throw new Error(`no palettes for ${theme}: set THEME_PALETTES`);
export const fontBudget =
  1000 * Number(inherited((text) => value(table(text, ''), 'font_budget_kb')) ?? 120);
// The fonts the theme offers, and the first that is a web font.
export const fonts =
  inherited((text) => list(table(text, 'options'), 'fonts'))
    ?.match(/"([a-z0-9-]+)"/g)
    .map((f) => f.slice(1, -1)) ?? [];
export const firstWebFont = fonts.find((f) => !f.startsWith('system-'));
// The theme's web font for code, when it has one.
export const codeFont = inherited((text) => value(table(text, ''), 'font_code'));
// Each structural option the theme offers, with its values.
export const structural = Object.fromEntries(
  ['header_style', 'post_list', 'sidebar', 'featured_images'].flatMap((key) => {
    const values = inherited((text) => list(table(text, 'options'), key));
    return values ? [[key, values.match(/"([a-z_]+)"/g).map((v) => v.slice(1, -1))]] : [];
  }),
);
// The front page the kernel draws for the theme's design (`signature`), and
// whether that is a lead story.
export const signature = inherited((text) => value(table(text, ''), 'signature'));
export const drawsLead = signature === 'lead';
// The theme's default faces (the kernel's are the system sans), and whether
// they are web fonts.
export const defaultFaces = Object.fromEntries(
  ['font_heading', 'font_body'].map((key) => [key, inherited((text) => value(table(text, 'defaults'), key)) ?? 'system-sans']),
);
export const defaultsLoadFonts = Object.values(defaultFaces).some((font) => !font.startsWith('system-'));

export const demoSite = demoSiteOf(themeChain);

const port = process.env.THEME_A11Y_PORT || '3000';
export const url = (site, path = '/') => `http://${site}.demo.test:${port}${path}`;

// The demo's ids: the first 16 bytes of SHA-256 over the row's key
// (crates/kernel/src/generate/demo.rs).
export function item(site, title) {
  const h = createHash('sha256').update(`demo:themes:item:${site}:${title}`).digest('hex');
  return `/item/${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20, 32)}`;
}

// Each page with a heading it must show, so no check passes on an error page.
export const pages = [
  ['front', url(demoSite), 'h1'],
  ['thread', url('family', item('family', 'The roof is on')), 'h1:text("The roof is on")'],
  [
    'code',
    url('kernel', item('kernel', 'Merge window notes: a new reclaim heuristic lands in mm')),
    'pre code',
  ],
  // A docs page: the docs tree, contents and pager tiles, and code blocks.
  ['docs', url('progetto', '/docs/reference'), 'nav.docs-tree'],
  ['search', url(demoSite, '/search?q=fig'), 'h1:text("Search")'],
  ['login', url(demoSite, '/user/login'), 'input[type=password]'],
  ['register', url(demoSite, '/user/register'), 'input[type=password]'],
];
const sites = [...new Set(pages.map(([, address]) => new URL(address).hostname))];

// Every spec's page fails its test on any request to a host but the one
// the page was opened on, whatever the width, scheme or fonts it ran with.
export const test = base.extend({
  page: async ({ page }, use) => {
    const elsewhere = [];
    page.on('request', (request) => {
      const target = new URL(request.url());
      if (['data:', 'blob:', 'about:'].includes(target.protocol)) return;
      // Opening a page is the one request that sets its host.
      if (request.isNavigationRequest() && request.frame() === page.mainFrame()) return;
      if (target.host !== new URL(page.url()).host) elsewhere.push(request.url());
    });
    await use(page);
    expect(elsewhere, 'requests to another host').toEqual([]);
  },
});

// `check(page, view)` on each page of `list`, opened in every palette,
// light and dark, at each size, with `settings` beside the palette. Each
// test carries its view for the job summary.
export const jobSizes = [390, 1440].map((width) => ({ width, height: 900 }));
export function eachView(check, name, { settings = {}, sizes = jobSizes, list = pages } = {}) {
  for (const palette of palettes) {
    test.describe(`${name}, ${palette}`, () => {
      test.beforeAll(async () => {
        await useSettings({ palette, ...settings });
      });

      for (const scheme of ['light', 'dark']) {
        for (const size of sizes) {
          for (const [page, address, shows] of list) {
            const view = { check: name, palette, scheme, width: size.width, page };
            test(`${page}, ${scheme}, ${size.width}`, async ({ page: tab }) => {
              viewed(view);
              await tab.emulateMedia({ colorScheme: scheme });
              await tab.setViewportSize(size);
              await open(tab, address, shows);
              await check(tab, view);
            });
          }
        }
      }
    });
  }
}

// Marks the running test with `view`; scripts/summary.mjs reads it, with
// the test's outcome, from the JSON report.
export function viewed(view) {
  test.info().annotations.push({ type: 'view', description: JSON.stringify(view) });
}

export async function open(page, address, shows) {
  const response = await page.goto(address);
  expect(response?.status(), address).toBe(200);
  await expect(page.locator(shows).first()).toBeVisible();
}

// Every demo site the pages are on uses `settings` for the theme, as a save
// would store them, and serves them before this returns.
export async function useSettings(settings) {
  const scratch = mkdtempSync(join(tmpdir(), 'theme-a11y-'));
  const file = join(scratch, 'settings.json');
  writeFileSync(file, JSON.stringify(settings));
  // The command parses every template once for each theme it finds, which is
  // most of its start, so it is given only the theme and its bases. The
  // server under test has every theme.
  const themes = join(scratch, 'themes');
  mkdirSync(themes);
  for (const { name, dir } of themeChain) cpSync(dir, join(themes, name), { recursive: true });
  let said;
  // Every site in one call: it spends most of its time starting up.
  try {
    ({ stdout: said } = await promisify(execFile)(
      process.env.TROVATO || 'target/debug/trovato',
      ['theme', 'set', sites.join(','), theme, '--settings', file],
      { cwd: root, env: { ...process.env, THEMES_DIR: themes } },
    ));
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
  // The server rebuilds its theme map on the generation bump; until every
  // site serves the sheet and the `<body>` classes the command named, a check
  // would test the previous settings.
  const named = [...said.matchAll(/^The site at (\S+) now uses .*\n  stylesheet (\S+), body class "([^"]*)"$/gm)];
  expect(named.map(([, host]) => host), said).toEqual(sites);
  for (const [, host, sheet, classes] of named) {
    const expected = `${sheet} ${classes}`;
    const deadline = Date.now() + 10_000;
    for (let now = await served(host); now !== expected; now = await served(host)) {
      if (Date.now() > deadline) {
        throw new Error(`${host} serves ${now}, not ${expected}, 10 s after ${JSON.stringify(settings)}`);
      }
      await new Promise((r) => setTimeout(r, 100));
    }
  }
}

// The site's stylesheet and `<body>` classes.
async function served(host) {
  // node:http, because fetch drops a `host` header and would ask the stock site.
  const html = await new Promise((resolve, reject) => {
    get({ host: '127.0.0.1', port, path: '/user/login', headers: { host } }, (response) => {
      let body = '';
      response.setEncoding('utf8').on('data', (chunk) => (body += chunk)).on('end', () => resolve(body));
    }).on('error', reject);
  });
  const found = html.match(/\/_theme\/[0-9a-f]{64}\.css/)?.[0];
  if (!found) throw new Error(`${host} links no site stylesheet`);
  return `${found} ${html.match(/<body class="([^"]*)"/)?.[1] ?? ''}`;
}

// A screenshot kept with the run's results, named for the theme and `name`.
export function shoot(page, name, options = {}) {
  return page.screenshot({ path: join(results, 'screenshots', `${theme}-${name}.png`), ...options });
}

export function record(file, row) {
  mkdirSync(results, { recursive: true });
  appendFileSync(join(results, file), `${JSON.stringify(row)}\n`);
}

// Signs in as the family journal's owner, from inside the page: only the
// browser resolves *.demo.test. Once for the worker, as the login is rate
// limited; a test takes the cookies.
let owner;
export async function signIn(page) {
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
    ['marta', process.env.THEME_A11Y_PASSWORD],
  );
  expect(status, 'the owner signs in').toBe(200);
  owner = await page.context().cookies();
}
