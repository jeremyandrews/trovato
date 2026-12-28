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
// `npm test` still runs a theme's checks whole. The Admin accessibility job
// deals and checks its parts with the same code (tests/admin-a11y/scripts/parts.mjs).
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
// location, which for `eachView` is demo.mjs. Where the configuration has
// projects, the file is named with the test's: `[dark] › axe.spec.mjs`.
export function testsOf(report) {
  const walk = (suite, path) => [
    ...(suite.specs ?? []).flatMap((spec) =>
      spec.tests.map(({ projectName }) => {
        const [file, ...titles] = [...path, spec.title];
        return [projectName ? `[${projectName}] › ${file}` : file, ...titles];
      }),
    ),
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

// A theme's checks, as `main` takes a set of checks: what the table calls
// one, the artifact each part's results are kept in, the tests listed without
// running any, their groups, and how to run a part.
const themes = {
  heading: 'Theme',
  artifact: (theme, part) => `theme-a11y-${theme}-${part}`,
  list: (theme) => listed('npx', ['playwright', 'test'], { cwd: root, env: { ...process.env, THEME: theme } }),
  groups: (tests) => groupsOf(tests),
  run: (part) => spawnSync('npx', ['playwright', 'test', '--grep', grepOf(part)], { cwd: root, stdio: 'inherit' }),
};

// The tests a Playwright command would run.
export function listed(command, args, options) {
  const { stdout, status, stderr } = spawnSync(command, [...args, '--list', '--reporter=json'], {
    ...options,
    encoding: 'utf8',
    maxBuffer: 1 << 28,
  });
  if (status !== 0) throw new Error(`the tests cannot be listed\n${stderr}${stdout?.slice(0, 4000)}`);
  return testsOf(JSON.parse(stdout));
}

function listOf(checks, name) {
  const tests = checks.list(name);
  if (tests.length === 0) throw new Error(`${name} has no tests`);
  return tests;
}

function run(checks, name, which) {
  const [part, count] = (which ?? '').split('/').map(Number);
  if (!(part >= 1 && part <= count)) throw new Error(`which part? 1/2 is the first of two, not ${which}`);
  const tests = listOf(checks, name);
  const mine = partsOf(checks.groups(tests), count)[part - 1];
  const size = mine.groups.reduce((n, group) => n + group.tests.length, 0);
  console.log(`${name}, part ${part} of ${count}: ${size} of ${tests.length} tests, about ${Math.round(mine.cost / 1000)} s`);
  return checks.run(mine).status ?? 1;
}

function reportUnder(dir) {
  const file = existsSync(dir)
    ? readdirSync(dir, { recursive: true }).find((name) => /(^|[\\/])results\.json$/.test(name))
    : undefined;
  return file && JSON.parse(readFileSync(join(dir, file), 'utf8'));
}

function verify(checks, dir, count, names) {
  if (!dir || !(Number(count) >= 1) || names.length === 0) throw new Error('verify <dir> <parts> <theme>...');
  let failed = false;
  console.log('| ' + checks.heading + ' | Tests listed | Tests run, by part | Skipped, by part | Result |\n|---|---|---|---|---|');
  const details = [];
  for (const name of names) {
    const whole = listOf(checks, name);
    const faults = [];
    const skipped = [];
    const parts = Array.from({ length: Number(count) }, (_, i) => {
      const report = reportUnder(join(dir, checks.artifact(name, i + 1)));
      if (!report) faults.push(`part ${i + 1} left no results`);
      skipped.push(report?.stats?.skipped ?? '?');
      return report ? testsOf(report) : [];
    });
    faults.push(...faultsOf(whole, parts));
    failed ||= faults.length > 0;
    console.log(`| ${name} | ${whole.length} | ${parts.map((tests) => tests.length).join(' + ')} | ${skipped.join(' + ')} | ${faults.length ? 'fail' : 'every test once'} |`);
    for (const fault of faults.slice(0, 20)) details.push(`${name}: ${fault}`);
    if (faults.length > 20) details.push(`${name}: and ${faults.length - 20} more`);
  }
  for (const line of details) console.error(`::error::${line}`);
  return failed ? 1 : 0;
}

// The exit code of `run <part>/<parts>` or `verify <dir> <parts>` for these
// checks, whose names are `names`; a run is of the first.
export function main(checks, names, [command, ...args]) {
  if (command === 'run') return run(checks, names[0], args[0]);
  if (command === 'verify') return verify(checks, args[0], args[1], names);
  throw new Error('run <part>/<parts>, or verify <dir> <parts>');
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [command, dir, count, ...named] = process.argv.slice(2);
  const names = command === 'run' ? [process.env.THEME || 'foglio'] : named;
  process.exitCode = main(themes, names, [command, dir, count]);
}
