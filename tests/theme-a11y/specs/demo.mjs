// What every spec shares: the theme under test, its palettes and budget,
// the demo pages, and switching the demo blogs' settings.
import { expect } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '../../..');
export const results = join(root, 'tests/theme-a11y/test-results');

export const theme = process.env.THEME || 'foglio';
const themesDir = process.env.THEMES_DIR?.split(',')[0] || join(root, 'themes');
const manifest = readFileSync(join(themesDir, theme, 'theme.toml'), 'utf8');
// A child theme that adds no palette of its own names its base's here.
export const palettes = process.env.THEME_PALETTES?.split(',') ??
  [...manifest.matchAll(/^\[\[palettes\]\]\nid = "([a-z0-9_-]+)"/gm)].map((m) => m[1]);
if (palettes.length === 0) throw new Error(`no palettes for ${theme}: set THEME_PALETTES`);
export const fontBudget = 1000 * Number(manifest.match(/^font_budget_kb = (\d+)/m)?.[1] ?? 120);
export const firstWebFont = manifest
  .match(/^fonts = \[(.*)\]/m)?.[1]
  .match(/"([a-z0-9-]+)"/g)
  .map((f) => f.slice(1, -1))
  .find((f) => !f.startsWith('system-'));

// The blog each theme's signature is drawn for (docs/design/themes.md,
// "Demo content (part (f))").
const signature = process.env.THEME_BLOG || { foglio: 'family' }[theme];
if (!signature) throw new Error(`no signature blog for ${theme}: set THEME_BLOG`);

const port = process.env.THEME_A11Y_PORT || '3000';
export const url = (blog, path = '/') => `http://${blog}.demo.test:${port}${path}`;

// The demo's ids: the first 16 bytes of SHA-256 over the row's key
// (crates/kernel/src/generate/demo.rs).
export function item(blog, title) {
  const h = createHash('sha256').update(`demo:themes:item:${blog}:${title}`).digest('hex');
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
  ['search', url(signature, '/search?q=fig'), 'h1:text("Search")'],
  ['login', url(signature, '/user/login'), 'input[type=password]'],
  ['register', url(signature, '/user/register'), 'input[type=password]'],
];
const blogs = [...new Set(pages.map(([, address]) => new URL(address).hostname))];

export async function open(page, address, shows) {
  const response = await page.goto(address);
  expect(response?.status(), address).toBe(200);
  await expect(page.locator(shows).first()).toBeVisible();
}

// Every demo blog the pages are on uses `settings` for the theme, as a save
// would store them, and serves them before this returns.
export async function useSettings(settings) {
  const file = join(mkdtempSync(join(tmpdir(), 'theme-a11y-')), 'settings.json');
  writeFileSync(file, JSON.stringify(settings));
  const before = await sheet(blogs[0]);
  for (const host of blogs) {
    execFileSync(
      process.env.TROVATO || 'target/debug/trovato',
      ['theme', 'set', host, theme, '--settings', file],
      { cwd: root, stdio: 'pipe' },
    );
  }
  // The server rebuilds its theme map on the generation bump; wait for it
  // when the sheet must change (the seed left each blog on its defaults).
  const last = useSettings.last ?? { palette: palettes[0] };
  const changed = JSON.stringify(settings) !== JSON.stringify(last);
  for (let i = 0; changed && i < 100 && (await sheet(blogs[0])) === before; i++) {
    await new Promise((r) => setTimeout(r, 100));
  }
  useSettings.last = settings;
}

async function sheet(host) {
  const html = await (await fetch(`http://127.0.0.1:${port}/user/login`, { headers: { host } })).text();
  return html.match(/\/_theme\/[0-9a-f]{64}\.css/)?.[0];
}

// The requests a page makes to any host but its own.
export function offOrigin(page, address) {
  const host = new URL(address).host;
  const seen = [];
  page.on('request', (request) => {
    const target = new URL(request.url());
    if (!['data:', 'blob:'].includes(target.protocol) && target.host !== host) {
      seen.push(request.url());
    }
  });
  return seen;
}

export function record(file, row) {
  mkdirSync(results, { recursive: true });
  appendFileSync(join(results, file), `${JSON.stringify(row)}\n`);
}
