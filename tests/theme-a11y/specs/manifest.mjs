// Reading a theme's `theme.toml` and its bases', as the kernel finds them,
// with no browser: the specs read the theme under test through this, and
// scripts/manifest.test.mjs checks it with plain `node --test`.
import { existsSync, readFileSync } from 'node:fs';
import { delimiter, join } from 'node:path';

// The lines of a `[name]` table, or the top level before any table.
export function table(text, name) {
  const lines = text.split('\n');
  const start = name ? lines.indexOf(`[${name}]`) + 1 : 0;
  if (name && start === 0) return '';
  const end = lines.findIndex((line, i) => i >= start && line.startsWith('['));
  return lines.slice(start, end < 0 ? undefined : end).join('\n');
}

// A key's value: a quoted string, or a bare number or boolean, with or
// without a comment after it.
export function value(text, key) {
  const found = text.match(new RegExp(`^${key}\\s*=\\s*(?:"([^"\\n]*)"|([^\\s#"]+))\\s*(?:#.*)?$`, 'm'));
  return found ? (found[1] ?? found[2]) : undefined;
}

// An array's entries, which TOML lets run over several lines.
export const list = (text, key) => text.match(new RegExp(`^${key}\\s*=\\s*\\[([^\\]]*)\\]`, 'm'))?.[1];

// The theme first, then each base it inherits from, each as its name,
// directory and manifest text, down to but not including stock, which is built into the
// kernel and has no manifest. `dirs` are absolute, a later one's theme
// replacing an earlier one's, as the kernel's THEMES_DIR entries do.
export function chainOf(theme, dirs) {
  const manifestOf = (name) => {
    for (const dir of [...dirs].reverse()) {
      const file = join(dir, name, 'theme.toml');
      if (existsSync(file)) return { name, dir: join(dir, name), text: readFileSync(file, 'utf8') };
    }
    throw new Error(`no theme ${name} in ${dirs.join(delimiter)}`);
  };
  const chain = [];
  for (let name = theme; name && name !== 'stock'; name = value(table(chain.at(-1).text, ''), 'base')) {
    chain.push(manifestOf(name));
  }
  return chain;
}

// What the theme says, or the nearest base that says it.
export const inheritedIn = (chain) => (read) => chain.map(({ text }) => read(text)).find((found) => found !== undefined);

// The demo site the theme's signature is drawn for (docs/design/themes.md,
// "Demo content (part (f))"): `THEME_SITE`, or the manifest's `demo_site`,
// a child taking its base's. Stock, which has no manifest, is drawn for
// `family`.
export function demoSiteOf(chain, env = process.env) {
  const site = env.THEME_SITE ||
    (chain.length === 0 ? 'family' : inheritedIn(chain)((text) => value(table(text, ''), 'demo_site')));
  if (!site) {
    throw new Error(
      `no demo site for ${chain[0].name}: add demo_site = "<site>" to its theme.toml, or set THEME_SITE`,
    );
  }
  return site;
}
