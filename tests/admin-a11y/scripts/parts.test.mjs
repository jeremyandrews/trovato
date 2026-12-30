// How the Admin accessibility job splits its checks and proves that the parts
// ran them all (parts.mjs), on a small report: `node --test
// tests/admin-a11y/scripts/parts.test.mjs`, with no browser or packages. The
// CI job that builds the kernel runs it before any part starts.
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';
import { test } from 'node:test';
import { main, partsOf, testsOf } from '../../theme-a11y/scripts/parts.mjs';
import { checksIn, everyMode, filesOf, modesIn, testListOf } from './parts.mjs';

const modes = ['light', 'dark', 'narrow', 'rtl'];
const reportIn = (chosen) => {
  const spec = (title) => ({ title, tests: chosen.map((projectName) => ({ projectName })) });
  return {
    suites: [
      { title: 'axe.spec.mjs', specs: ['/admin', '/admin/content', '/admin/people'].map(spec) },
      { title: 'lists.spec.mjs', specs: [spec('select all')], suites: [{ title: 'with JavaScript off', specs: [spec('select all')] }] },
      { title: 'new.spec.mjs', specs: [spec('not in costs.json')] },
    ],
  };
};
const report = reportIn(modes);
const tests = testsOf(report);
// The report of a part, as Playwright writes it for a `--test-list`.
const ranBy = (part) => {
  const files = new Set(testListOf(part).trimEnd().split('\n'));
  const keep = (suite, file) => ({
    title: suite.title,
    specs: suite.specs?.map((it) => ({ ...it, tests: it.tests.filter(({ projectName }) => files.has(`[${projectName}] › ${file}`)) })),
    suites: suite.suites?.map((inner) => keep(inner, file)),
  });
  return { stats: { skipped: 1 }, suites: report.suites.map((suite) => keep(suite, suite.title)) };
};
const verified = (reports, count, whole = tests) => {
  const dir = mkdtempSync(join(tmpdir(), 'admin-parts-'));
  try {
    for (const [i, it] of reports.entries()) {
      if (!it) continue;
      mkdirSync(join(dir, `admin-a11y-report-${i + 1}`));
      writeFileSync(join(dir, `admin-a11y-report-${i + 1}`, 'results.json'), JSON.stringify(it));
    }
    return main({ ...checksIn(modes), list: () => whole }, ['administration'], ['verify', dir, String(count)]);
  } finally {
    rmSync(dir, { recursive: true });
  }
};

test('a spec file in one mode is never divided, its describes included', () => {
  const groups = filesOf(tests);
  assert.equal(groups.length, 12);
  assert.deepEqual(groups.filter(({ file }) => file.endsWith('› lists.spec.mjs')).map((group) => group.tests.length), [2, 2, 2, 2]);
});

test('axe.spec.mjs is spread over the parts', () => {
  for (const part of partsOf(filesOf(tests), 2)) {
    assert.equal(part.groups.filter(({ file }) => file.endsWith('› axe.spec.mjs')).length, 2);
  }
});

test('for any number of parts, every test runs once and the check passes', () => {
  for (const count of [1, 2, 3, 5]) {
    assert.equal(verified(partsOf(filesOf(tests), count).map(ranBy), count), 0, `${count} parts`);
  }
});

test('the check fails when a part is missing, repeated or short of a test', () => {
  const [one, two] = partsOf(filesOf(tests), 2).map(ranBy);
  assert.equal(verified([one, two], 2), 0);
  assert.equal(verified([one, null], 2), 1, 'part 2 left no results');
  assert.equal(verified([one], 1), 1, 'one part of two is not the whole');
  assert.equal(verified([one, one], 2), 1, 'part 1 twice');
  assert.equal(verified([one, two, two], 3), 1, 'part 2 twice');
  const short = structuredClone(two);
  short.suites[0].specs.pop();
  assert.equal(verified([one, short], 2), 1, 'a test left out');
});

const pair = ['light', 'rtl'];
const pairTests = testsOf(reportIn(pair));

test('two modes are dealt and checked by themselves', () => {
  for (const count of [1, 2]) {
    const parts = partsOf(filesOf(pairTests), count);
    assert.ok(parts.every((part) => part.groups.every(({ file }) => /^\[(light|rtl)\] /.test(file))));
    assert.equal(verified(parts.map(ranBy), count, pairTests), 0, `${count} parts`);
  }
});

test('the check fails on a report of a mode too few or too many', () => {
  assert.equal(verified([reportIn(pair)], 1, pairTests), 0);
  assert.equal(verified([reportIn(['light'])], 1, pairTests), 1, 'rtl was not run');
  assert.equal(verified([reportIn(['light', 'dark'])], 1, pairTests), 1, 'dark for rtl');
  assert.equal(verified([reportIn(['light', 'narrow', 'rtl'])], 1, pairTests), 1, 'narrow was not asked for');
  assert.equal(verified([reportIn(pair)], 1), 1, 'two modes where every mode was wanted');
});

test('the modes are those npm test runs, or a list of them', () => {
  assert.deepEqual(everyMode, modes);
  assert.deepEqual(modesIn(undefined), modes);
  assert.deepEqual(modesIn(''), modes);
  assert.deepEqual(modesIn('["light","rtl"]'), pair);
  for (const odd of ['["light","sepia"]', '["webkit"]', '[]', '"light"', 'all', '{}']) {
    assert.throws(() => modesIn(odd), undefined, odd);
  }
});

test('Playwright is asked for the chosen modes alone, to list and to run', () => {
  const dir = mkdtempSync(join(tmpdir(), 'admin-npx-'));
  const path = process.env.PATH;
  const log = join(dir, 'asked');
  try {
    writeFileSync(join(dir, 'report.json'), JSON.stringify(reportIn(pair)));
    // Stands in for npx: writes its arguments down, one call a line.
    const npx = `#!/bin/sh\necho "$*" >> '${log}'\ncat '${join(dir, 'report.json')}'\n`;
    writeFileSync(join(dir, 'npx'), npx, { mode: 0o755 });
    process.env.PATH = `${dir}${delimiter}${path}`;
    const { list, run } = checksIn(pair);
    assert.equal(list().length, pairTests.length);
    assert.equal(run(partsOf(filesOf(pairTests), 1)[0]).status, 0);
  } finally {
    process.env.PATH = path;
  }
  const calls = readFileSync(log, 'utf8').trimEnd().split('\n');
  rmSync(dir, { recursive: true });
  assert.equal(calls.length, 2);
  for (const call of calls) assert.deepEqual(call.match(/--project=\S+/g), ['--project=light', '--project=rtl'], call);
  assert.match(calls[0], / --list /);
  assert.match(calls[1], / --test-list /);
});
