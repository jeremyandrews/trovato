// How far the `map` kernel behaviour moves a map, along one axis, to show a
// pin's card (static/js/behaviours/map.js; docs/design/display.md, "Maps").
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

async function load() {
  globalThis.window = { matchMedia: () => ({ matches: false }) };
  globalThis.document = { readyState: 'complete', querySelectorAll: () => [], addEventListener() {} };
  return import(pathToFileURL(path.join(__dirname, '..', 'behaviours', 'map.js')).href);
}

const moveFor = async (card, size, margin, route) => (await load()).moveFor(card, size, margin, () => route);

test('a card that fits moves nothing', async () => {
  const { moveFor: move } = await load();
  // Nor is its route measured, which may have 2,000 points.
  const never = () => assert.fail('the route was measured');
  assert.equal(move([16, 200], 300, 16, never), 0);
  assert.equal(move([100, 284], 300, 16, never), 0);
});

test('a card past an edge is brought to the margin and no further', async () => {
  assert.equal(await moveFor([-40, 160], 300, 16, null), -56);
  assert.equal(await moveFor([150, 350], 300, 16, null), 66);
  assert.equal(await moveFor([10, 210], 300, 16, null), -6);
});

test('the margin gives way for a route on show, and the card never does', async () => {
  assert.equal(await moveFor([150, 350], 300, 16, [60, 250]), 60);
  assert.equal(await moveFor([150, 350], 300, 16, [20, 250]), 50, 'no room for both');
  assert.equal(await moveFor([-40, 160], 300, 16, [60, 250]), -50);
  assert.equal(await moveFor([-40, 160], 300, 16, [60, 290]), -40, 'no room for both');
  assert.equal(await moveFor([150, 350], 300, 16, [-5, 250]), 66, 'the route was cut already');
  assert.equal(await moveFor([10, 210], 300, 16, [60, 300]), 0, 'only the margin is missing');
});
