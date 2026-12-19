// What every spec shares: the theme under test, its palettes and budget,
// the demo pages, and switching the demo sites' settings.
import { test as base, expect } from '@playwright/test';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { get } from 'node:http';
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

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
function manifestOf(name) {
  for (const dir of [...dirs].reverse()) {
    const file = join(dir, name, 'theme.toml');
    if (existsSync(file)) return readFileSync(file, 'utf8');
  }
  throw new Error(`no theme ${name} in ${dirs.join(delimiter)}`);
}
// The lines of a `[name]` table, or the top level before any table.
function table(text, name) {
  const lines = text.split('\n');
  const start = name ? lines.indexOf(`[${name}]`) + 1 : 0;
  if (name && start === 0) return '';
  const end = lines.findIndex((line, i) => i >= start && line.startsWith('['));
  return lines.slice(start, end < 0 ? undefined : end).join('\n');
}
const value = (text, key) => text.match(new RegExp(`^${key}\\s*=\\s*"?([^"\\n]+?)"?\\s*$`, 'm'))?.[1];
// An array's entries, which TOML lets run over several lines.
const list = (text, key) => text.match(new RegExp(`^${key}\\s*=\\s*\\[([^\\]]*)\\]`, 'm'))?.[1];
// The theme first, then each base it inherits from.
const chain = [];
for (let name = theme; name; name = value(table(chain.at(-1), ''), 'base')) {
  chain.push(manifestOf(name));
}
// What the theme says, or the nearest base that says it.
const inherited = (read) => chain.map(read).find((found) => found !== undefined);

// A base's palettes first, then each child's additions.
export const palettes = process.env.THEME_PALETTES?.split(',') ??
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
// Each structural option the theme offers, with its values.
export const structural = Object.fromEntries(
  ['header_style', 'post_list', 'sidebar', 'featured_images'].flatMap((key) => {
    const values = inherited((text) => list(table(text, 'options'), key));
    return values ? [[key, values.match(/"([a-z_]+)"/g).map((v) => v.slice(1, -1))]] : [];
  }),
);
// Whether the kernel draws the theme a lead story (`signature = "lead"`).
export const drawsLead = inherited((text) => value(table(text, ''), 'signature')) === 'lead';
// The theme's default faces (the kernel's are the system sans), and whether
// they are web fonts.
export const defaultFaces = Object.fromEntries(
  ['font_heading', 'font_body'].map((key) => [key, inherited((text) => value(table(text, 'defaults'), key)) ?? 'system-sans']),
);
// Every `[defaults]` value, a child's replacing its base's.
const defaults = Object.assign(
  {},
  ...[...chain].reverse().map((text) =>
    Object.fromEntries([...table(text, 'defaults').matchAll(/^([a-z_]+)\s*=\s*"([^"]*)"/gm)].map((m) => [m[1], m[2]]))),
);
// Settings as the kernel resolves them: a key left out takes its default.
const effective = (settings) =>
  JSON.stringify(Object.entries({ ...defaults, ...settings }).sort(([a], [b]) => a.localeCompare(b)));
export const defaultsLoadFonts = Object.values(defaultFaces).some((font) => !font.startsWith('system-'));

// The site each theme's signature is drawn for (docs/design/themes.md,
// "Demo content (part (f))").
const signature = process.env.THEME_SITE || { foglio: 'family', locanda: 'venue', rivista: 'magazine', bolina: 'sailing' }[theme];
if (!signature) throw new Error(`no signature site for ${theme}: set THEME_SITE`);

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
  ['front', url(signature), 'h1'],
  ['thread', url('family', item('family', 'The roof is on')), 'h1:text("The roof is on")'],
  [
    'code',
    url('kernel', item('kernel', 'Merge window notes: a new reclaim heuristic lands in mm')),
    'pre code',
  ],
  // A docs page: the docs tree, contents and pager tiles, and code blocks.
  ['docs', url('progetto', '/docs/reference'), 'nav.docs-tree'],
  ['search', url(signature, '/search?q=fig'), 'h1:text("Search")'],
  ['login', url(signature, '/user/login'), 'input[type=password]'],
  ['register', url(signature, '/user/register'), 'input[type=password]'],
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
  // The settings last applied, kept in a file so a new worker (Playwright
  // starts one after a failure) knows them; the seed leaves the defaults.
  const state = join(results, 'settings.json');
  const last = existsSync(state) ? readFileSync(state, 'utf8') : JSON.stringify({ palette: palettes[0] });
  // Two settings that resolve alike (a structural value that is the
  // default) serve the same sheet and classes: nothing to wait for.
  const changed = effective(settings) !== effective(JSON.parse(last));
  const before = new Map();
  for (const host of sites) before.set(host, await served(host));
  // Every site at once: each call spends most of its time starting up.
  try {
    await Promise.all(
      sites.map((host) =>
        promisify(execFile)(
          process.env.TROVATO || 'target/debug/trovato',
          ['theme', 'set', host, theme, '--settings', file],
          { cwd: root },
        ),
      ),
    );
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
  mkdirSync(results, { recursive: true });
  writeFileSync(state, JSON.stringify(settings));
  // The server rebuilds its theme map on the generation bump; until every
  // site serves a new sheet or, for a structural option alone, new `<body>`
  // classes, a check would test the previous settings.
  if (!changed) return;
  for (const host of sites) {
    const deadline = Date.now() + 10_000;
    while ((await served(host)) === before.get(host)) {
      if (Date.now() > deadline) {
        throw new Error(`${host} still serves ${before.get(host)} 10 s after ${JSON.stringify(settings)}`);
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
  return `${found} ${html.match(/<body class="([^"]*)"/)?.[1]}`;
}

// A screenshot kept with the run's results, named for the theme and `name`.
export function shoot(page, name, options = {}) {
  return page.screenshot({ path: join(results, 'screenshots', `${theme}-${name}.png`), ...options });
}

export function record(file, row) {
  mkdirSync(results, { recursive: true });
  appendFileSync(join(results, file), `${JSON.stringify(row)}\n`);
}
