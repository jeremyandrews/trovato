// The Admin accessibility job's checks in parts (docs/admin/accessibility.md,
// "In CI"). Each part runs beside its own database, Redis and server, so one
// part's right-to-left mode never changes the language another reads. The
// dealing and the checking are the Theme accessibility job's
// (tests/theme-a11y/scripts/parts.mjs).
//
//   node scripts/parts.mjs run 1/2          run the first of two parts
//   node scripts/parts.mjs verify <dir> 2   the parts whose results are under
//                                           <dir>/admin-a11y-report-<part> ran
//                                           every test once
//
// `npm test` still runs the checks whole.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { groupsOf, listed, main } from '../../theme-a11y/scripts/parts.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');

// What a test costs on GitHub's runners, in milliseconds, by its mode and
// spec file. Only the balance of the parts rests on these: a file not named
// here takes the last, and every test runs whatever they say.
const COSTS = JSON.parse(readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'costs.json'), 'utf8'));

// A spec file in one mode (project) is the least a part takes, so what its
// tests leave for the next, and its `beforeAll`, stay together. axe.spec.mjs,
// half of the time, is four of them.
export const filesOf = (tests) => groupsOf(tests.map(([file, ...titles]) => [file, titles.join(' › ')]), COSTS);

// What `--test-list` picks a part's tests with: `[dark] › axe.spec.mjs`.
export const testListOf = (part) => part.groups.map(({ file }) => `${file}\n`).join('');

export const checks = {
  heading: 'Checks',
  artifact: (_, part) => `admin-a11y-report-${part}`,
  list: () => listed('npm', ['test', '--silent', '--'], { cwd: root }),
  groups: filesOf,
  run: (part) => {
    const dir = mkdtempSync(join(tmpdir(), 'admin-a11y-'));
    try {
      writeFileSync(join(dir, 'tests'), testListOf(part));
      return spawnSync('npm', ['test', '--', '--test-list', join(dir, 'tests')], { cwd: root, stdio: 'inherit' });
    } finally {
      rmSync(dir, { recursive: true });
    }
  },
};

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  process.exitCode = main(checks, ['administration'], process.argv.slice(2));
}
