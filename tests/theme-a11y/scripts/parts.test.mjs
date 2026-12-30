// How the Theme accessibility job splits a theme's checks and proves that the
// parts ran them all (parts.mjs), on small reports: `node --test
// tests/theme-a11y/scripts/parts.test.mjs`, with no browser or packages. The
// CI job that lists the themes runs it before any part starts.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { faultsOf, grepOf, groupsOf, partsOf, testsOf } from './parts.mjs';

const costs = { settings: 10, tests: { 'sweep.spec.mjs sweep': 3, 'axe.spec.mjs': 2, other: 1 } };
const spec = (title) => ({ title, tests: [{}] });
// As Playwright reports them: the tests `eachView` makes are located in
// demo.mjs and belong to the file that called it.
const report = {
  suites: [
    {
      title: 'axe.spec.mjs',
      suites: ['bianco', 'bianco (dark)'].map((palette) => ({
        title: `axe, ${palette}`,
        specs: ['front, light, 390', 'front, dark, 390'].map((title) => ({ ...spec(title), file: 'demo.mjs' })),
      })),
    },
    {
      title: 'lead.spec.mjs',
      suites: [{ title: 'the lead', specs: [spec('alone')], suites: [{ title: 'images off', specs: [spec('390')] }] }],
    },
    {
      title: 'sweep.spec.mjs',
      suites: ['text_size 1', 'text_size 1.25'].map((option) => ({
        title: `sweep, ${option}`,
        specs: ['front, 1440', 'front, 320', 'login, 1440'].map(spec),
      })),
    },
    { title: 'venue.spec.mjs', specs: [spec('tiles stay')], suites: [{ title: 'tiles stay put', specs: [spec('en')] }] },
  ],
};
const tests = testsOf(report);
// The tests Playwright would run for a part: `--grep` on the titles, joined.
const picked = (part) => tests.filter((path) => new RegExp(grepOf(part)).test(` ${path.join(' ')}`));

test('a test is known by its titles from the spec file down', () => {
  assert.equal(tests.length, 14);
  assert.deepEqual(tests[0], ['axe.spec.mjs', 'axe, bianco', 'front, light, 390']);
  assert.ok(tests.some((path) => path.join('/') === 'lead.spec.mjs/the lead/images off/390'));
});

test('a test is named with its project where the configuration has projects', () => {
  const both = { title: 'a', tests: [{ projectName: 'light' }, { projectName: 'dark' }] };
  assert.deepEqual(testsOf({ suites: [{ title: 'axe.spec.mjs', specs: [both] }] }), [
    ['[light] › axe.spec.mjs', 'a'],
    ['[dark] › axe.spec.mjs', 'a'],
  ]);
});

test('tests that share their settings stay in one group, with one settings cost', () => {
  const groups = groupsOf(tests, costs);
  assert.deepEqual(groups.map(({ file, describe, tests, cost }) => [file, describe, tests.length, cost]), [
    ['axe.spec.mjs', 'axe, bianco', 2, 14],
    ['axe.spec.mjs', 'axe, bianco (dark)', 2, 14],
    ['lead.spec.mjs', 'the lead', 2, 12],
    ['sweep.spec.mjs', 'sweep, text_size 1', 3, 19],
    ['sweep.spec.mjs', 'sweep, text_size 1.25', 3, 19],
    ['venue.spec.mjs', null, 1, 11],
    ['venue.spec.mjs', 'tiles stay put', 1, 11],
  ]);
});

test('for any number of parts, their greps pick every test once', () => {
  for (const count of [1, 2, 3, 7, 9]) {
    const parts = partsOf(groupsOf(tests, costs), count);
    assert.equal(parts.length, count);
    const filled = parts.filter((part) => part.groups.length > 0);
    assert.deepEqual(faultsOf(tests, filled.map(picked)), [], `${count} parts`);
  }
});

test('the parts are balanced by cost and the same every time', () => {
  const [a, b] = partsOf(groupsOf(tests, costs), 2);
  assert.ok(Math.abs(a.cost - b.cost) <= 19, `${a.cost} and ${b.cost}`);
  assert.deepEqual(partsOf(groupsOf([...tests].reverse(), costs), 2).map(grepOf).sort(), [grepOf(a), grepOf(b)].sort());
});

test('a dropped part, a test run twice and a stranger are each named', () => {
  const ran = partsOf(groupsOf(tests, costs), 2).map(picked);
  const dropped = faultsOf(tests, [ran[0]]);
  assert.equal(dropped.length, ran[1].length);
  assert.ok(dropped.every((fault) => fault.startsWith('not run: ')));
  assert.deepEqual(faultsOf(tests, [...ran, [tests[0]]]), ['run 2 times: axe.spec.mjs › axe, bianco › front, light, 390']);
  assert.deepEqual(faultsOf(tests, [...ran, [['new.spec.mjs', 'a']]]), ['not in the list: new.spec.mjs › a']);
});
