// The manifest reading the Theme accessibility job resolves each theme's
// demo site with (specs/manifest.mjs), on fixtures and on every theme under
// themes/: `node --test tests/theme-a11y/scripts/manifest.test.mjs`. The CI
// job that lists the themes runs it before any shard starts.
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readdirSync, existsSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { chainOf, demoSiteOf, inheritedIn, table, value } from '../specs/manifest.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '../../..');

// A THEMES_DIR of the given manifests, removed when the test ends.
function themes(t, manifests) {
  const dir = mkdtempSync(join(tmpdir(), 'theme-manifest-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  for (const [name, text] of Object.entries(manifests)) {
    mkdirSync(join(dir, name));
    writeFileSync(join(dir, name, 'theme.toml'), text);
  }
  return dir;
}

test('a value is read with or without a comment after it', () => {
  const text = [
    'demo_site = "sailing"   # the demo site the signature is drawn for',
    'font_budget_kb = 155 # Newsreader and Public Sans',
    'lead_photo = true',
    'name = "A # in a string"',
    '# demo_site = "family"',
  ].join('\n');
  assert.equal(value(text, 'demo_site'), 'sailing');
  assert.equal(value(text, 'font_budget_kb'), '155');
  assert.equal(value(text, 'lead_photo'), 'true');
  assert.equal(value(text, 'name'), 'A # in a string');
  assert.equal(value(text, 'missing'), undefined);
});

test('a child takes its base demo site, names its own, or THEME_SITE wins', (t) => {
  const dir = themes(t, {
    base: 'name = "Base"\ndemo_site = "family"\n\n[defaults]\ndemo_site = "kernel"\n',
    heir: 'name = "Heir"\nbase = "base"\n',
    own: 'name = "Own"\nbase = "base"\ndemo_site = "sailing"   # its own\n',
  });
  const heir = chainOf('heir', [dir]);
  assert.deepEqual(heir.map(({ name }) => name), ['heir', 'base']);
  assert.equal(demoSiteOf(heir, {}), 'family');
  assert.equal(demoSiteOf(chainOf('own', [dir]), {}), 'sailing');
  assert.equal(demoSiteOf(heir, { THEME_SITE: 'kernel' }), 'kernel');
  assert.equal(inheritedIn(heir)((text) => value(table(text, ''), 'name')), 'Heir');
});

test('a theme with no demo site anywhere in its chain names the key to add', (t) => {
  const dir = themes(t, {
    bare: 'name = "Bare"\n',
    heir: 'name = "Heir"\nbase = "bare"\n',
  });
  assert.throws(() => demoSiteOf(chainOf('heir', [dir]), {}), /no demo site for heir: add demo_site = "<site>"/);
});

test('a later THEMES_DIR entry replaces an earlier one', (t) => {
  const first = themes(t, { same: 'name = "One"\ndemo_site = "family"\n' });
  const second = themes(t, { same: 'name = "Two"\ndemo_site = "venue"\n' });
  assert.equal(demoSiteOf(chainOf('same', [first, second]), {}), 'venue');
});

test('every theme under themes/ resolves a demo site', () => {
  const dir = join(root, 'themes');
  const names = readdirSync(dir).filter((name) => existsSync(join(dir, name, 'theme.toml')));
  assert.ok(names.length > 0, 'no themes/*/theme.toml');
  for (const name of names) {
    assert.match(demoSiteOf(chainOf(name, [dir]), {}), /^[a-z0-9_-]+$/, name);
  }
});

test('stock, built into the kernel with no manifest, is drawn for family', (t) => {
  const dir = themes(t, { heir: 'name = "Heir"\nbase = "stock"\ndemo_site = "kernel"\n' });
  assert.deepEqual(chainOf('stock', [dir]), []);
  assert.equal(demoSiteOf(chainOf('stock', [dir]), {}), 'family');
  assert.deepEqual(chainOf('heir', [dir]).map(({ name }) => name), ['heir']);
});
