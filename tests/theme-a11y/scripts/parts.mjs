// The Theme accessibility job's checks in parts (docs/design/themes.md, "The
// parts of a theme's checks"). Each part runs beside its own database, Redis
// and server, so two parts never switch each other's settings.
//
//   node scripts/parts.mjs run 1/2             run the first of THEME's two parts
//   node scripts/parts.mjs verify <dir> 2 foglio rivista
//                                              the parts whose results are under
//                                              <dir>/theme-a11y-<theme>-<part>
//                                              ran every test once
//
// `npm test` still runs a theme's checks whole.
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');

// What a test costs on GitHub's runners, in milliseconds, by its spec file
// and, in the sweep, its kind; and what changing the settings costs each
// group once. Only the balance of the parts rests on these: a file not named
// here takes the last, and every test runs whatever they say.
const COSTS = JSON.parse(readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'costs.json'), 'utf8'));

// Every test of a Playwright JSON report (a run's, or `--list`'s) as its
// titles from the spec file down. The file is the suite's, not the test's
// location, which for `eachView` is demo.mjs.
export function testsOf(report) {
  const walk = (suite, path) => [
    ...(suite.specs ?? []).flatMap((spec) => spec.tests.map(() => [...path, spec.title])),
    ...(suite.suites ?? []).flatMap((inner) => walk(inner, [...path, inner.title])),
  ];
  return report.suites.flatMap((file) => walk(file, [file.title]));
}

// The tests that share a `beforeAll`, which no part may divide: a file's
// outermost `describe`, or the tests a file has outside any.
export function groupsOf(tests, costs = COSTS) {
  const groups = new Map();
  for (const path of tests) {
    const [file] = path;
    const describe = path.length > 2 ? path[1] : null;
    const key = JSON.stringify([file, describe]);
    const cost = costs.tests[`${file} ${describe?.split(',')[0]}`] ?? costs.tests[file] ?? costs.tests.other;
    const group = groups.get(key) ?? { file, describe, tests: [], cost: costs.settings };
    group.tests.push(path);
    group.cost += cost;
    groups.set(key, group);
  }
  return [...groups.values()];
}

// The groups dealt into `count` parts, dearest first, each to the part with
// the least so far. The same tests always make the same parts.
export function partsOf(groups, count) {
  const parts = Array.from({ length: count }, () => ({ cost: 0, groups: [] }));
  const order = [...groups].sort((a, b) => b.cost - a.cost || (label(a) < label(b) ? -1 : 1));
  for (const group of order) {
    const part = parts.reduce((least, it) => (it.cost < least.cost ? it : least));
    part.groups.push(group);
    part.cost += group.cost;
  }
  return parts;
}

const label = ({ file, describe }) => (describe === null ? file : `${file} ${describe}`);
const escaped = (text) => text.replace(/[.*+?^${}()|[\]\\/]/g, '\\$&');

// What `--grep` matches a part's tests with. Playwright tries it on a
// test's titles joined by spaces, the file's first. Each test is named
// whole: a group's title can be the start of another's.
export function grepOf(part) {
  const names = part.groups.flatMap((group) => group.tests.map((path) => escaped(path.join(' ')))).sort();
  return `(^|\\s)(${names.join('|')})$`;
}

// What the parts got wrong against the whole list: each test no part ran,
// that ran more than once, or that the list does not have.
export function faultsOf(whole, parts) {
  const count = (tests) => {
    const counts = new Map();
    for (const path of tests) counts.set(path.join(' › '), (counts.get(path.join(' › ')) ?? 0) + 1);
    return counts;
  };
  const listed = count(whole);
  const ran = count(parts.flat());
  return [
    ...[...listed].filter(([name]) => !ran.has(name)).map(([name]) => `not run: ${name}`),
    ...[...ran].filter(([name, n]) => listed.has(name) && n > listed.get(name)).map(([name, n]) => `run ${n} times: ${name}`),
    ...[...ran].filter(([name]) => !listed.has(name)).map(([name]) => `not in the list: ${name}`),
  ];
}

// Every test of THEME, listed without running any.
function listed(theme) {
  const { stdout, status, stderr } = spawnSync('npx', ['playwright', 'test', '--list', '--reporter=json'], {
    cwd: root,
    env: { ...process.env, THEME: theme },
    encoding: 'utf8',
    maxBuffer: 1 << 28,
  });
  if (status !== 0) throw new Error(`the tests of ${theme} cannot be listed\n${stderr}${stdout.slice(0, 4000)}`);
  const tests = testsOf(JSON.parse(stdout));
  if (tests.length === 0) throw new Error(`${theme} has no tests`);
  return tests;
}

function run(which) {
  const [part, count] = (which ?? '').split('/').map(Number);
  if (!(part >= 1 && part <= count)) throw new Error(`which part? 1/2 is the first of two, not ${which}`);
  const theme = process.env.THEME || 'foglio';
  const tests = listed(theme);
  const mine = partsOf(groupsOf(tests), count)[part - 1];
  const size = mine.groups.reduce((n, group) => n + group.tests.length, 0);
  console.log(`${theme}, part ${part} of ${count}: ${size} of ${tests.length} tests, about ${Math.round(mine.cost / 1000)} s`);
  const { status } = spawnSync('npx', ['playwright', 'test', '--grep', grepOf(mine)], { cwd: root, stdio: 'inherit' });
  return status ?? 1;
}

function reportUnder(dir) {
  const file = existsSync(dir)
    ? readdirSync(dir, { recursive: true }).find((name) => /(^|[\\/])results\.json$/.test(name))
    : undefined;
  return file && JSON.parse(readFileSync(join(dir, file), 'utf8'));
}

function verify([dir, count, ...themes]) {
  if (!(Number(count) >= 1) || themes.length === 0) throw new Error('verify <dir> <parts> <theme>...');
  let failed = false;
  console.log('| Theme | Tests listed | Tests run, by part | Result |\n|---|---|---|---|');
  const details = [];
  for (const theme of themes) {
    const whole = listed(theme);
    const faults = [];
    const parts = Array.from({ length: Number(count) }, (_, i) => {
      const report = reportUnder(join(dir, `theme-a11y-${theme}-${i + 1}`));
      if (!report) faults.push(`part ${i + 1} left no results`);
      return report ? testsOf(report) : [];
    });
    faults.push(...faultsOf(whole, parts));
    failed ||= faults.length > 0;
    console.log(`| ${theme} | ${whole.length} | ${parts.map((tests) => tests.length).join(' + ')} | ${faults.length ? 'fail' : 'every test once'} |`);
    for (const fault of faults.slice(0, 20)) details.push(`${theme}: ${fault}`);
    if (faults.length > 20) details.push(`${theme}: and ${faults.length - 20} more`);
  }
  for (const line of details) console.error(`::error::${line}`);
  return failed ? 1 : 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [command, ...args] = process.argv.slice(2);
  if (command === 'run') process.exitCode = run(args[0]);
  else if (command === 'verify') process.exitCode = verify(args);
  else throw new Error('run <part>/<parts>, or verify <dir> <parts> <theme>...');
}
