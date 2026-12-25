// The `load_more` kernel behaviour's `joinSection`
// (static/js/behaviours/load-more.js): a later page's rows join the list of
// their own group, numbered on from its last row, and a group within one
// already on the page goes beside its siblings, not at the end (B628). The
// real module over sections with only what it reads.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const vm = require('node:vm');

/** The module's own function, the module run as a script in a context. */
const context = vm.createContext({
  document: { readyState: 'complete', querySelectorAll: () => [], addEventListener() {} },
});
vm.runInContext(fs.readFileSync(path.join(__dirname, '..', 'behaviours', 'load-more.js'), 'utf8'), context);
const joinSection = (...args) => [...context.joinSection(...args)];

function row(number) {
  const shown = { textContent: String(number) };
  return { dataset: { number: String(number) }, shown, querySelector: () => shown };
}

/** A section of `group` (a list of labels) with its headings and rows. */
function section(page, group, headings, rows, numbered = true) {
  const list = {
    children: rows,
    hasAttribute: (name) => numbered && name === 'data-rows-numbered',
    append: (...items) => rows.push(...items),
    get lastElementChild() {
      return rows.at(-1);
    },
  };
  const node = {
    dataset: { group: JSON.stringify(group) },
    list,
    headings,
    querySelector: () => list,
    querySelectorAll: () => headings.map((h) => ({ remove: () => headings.splice(headings.indexOf(h), 1) })),
    after: (other) => page.splice(page.indexOf(node) + 1, 0, other),
  };
  return node;
}

test('rows of a group already here join its list, numbered on', () => {
  const page = [];
  page.push(section(page, ['Siena'], ['Siena'], [row(1), row(2)]), section(page, ['Lucca'], ['Lucca'], [row(1)]));
  const more = [row(1), row(2)];
  const added = joinSection(page, section([], ['Siena'], ['Siena'], [...more]));
  assert.deepEqual(added, more);
  assert.deepEqual(page[0].list.children.map((r) => [r.dataset.number, r.shown.textContent]), [
    ['1', '1'], ['2', '2'], ['3', '3'], ['4', '4'],
  ]);
  assert.equal(page[1].list.children.length, 1);
});

test('rows without numbers join as they are', () => {
  const page = [];
  page.push(section(page, [], [], [row('')], false));
  joinSection(page, section([], [], [], [row('')], false));
  assert.deepEqual(page[0].list.children.map((r) => r.dataset.number), ['', '']);
});

test('a group within one already here goes after its siblings, under the heading there', () => {
  const page = [];
  page.push(
    section(page, ['Tuscany', 'Siena'], ['Tuscany', 'Siena'], [row(1)]),
    section(page, ['Umbria', 'Assisi'], ['Umbria', 'Assisi'], [row(1)]),
  );
  const lucca = section([], ['Tuscany', 'Lucca'], ['Tuscany', 'Lucca'], [row(1)]);
  assert.deepEqual(joinSection(page, lucca), [lucca]);
  assert.equal(page[1], lucca);
  assert.deepEqual(lucca.headings, ['Lucca']);
});

test('a group new at every level is left for the end', () => {
  const page = [];
  page.push(section(page, ['Tuscany', 'Siena'], ['Tuscany', 'Siena'], [row(1)]));
  assert.deepEqual(joinSection(page, section([], ['Umbria', 'Assisi'], ['Umbria', 'Assisi'], [row(1)])), []);
});
