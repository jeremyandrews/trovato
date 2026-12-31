// How far the `map` kernel behaviour moves a map, along one axis, to show a
// pin's card (static/js/behaviours/map.js; docs/design/display.md, "Maps").
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

async function moveFor(...args) {
  globalThis.window = { matchMedia: () => ({ matches: false }) };
  globalThis.document = { readyState: 'complete', querySelectorAll: () => [], addEventListener() {} };
  const file = path.join(__dirname, '..', 'behaviours', 'map.js');
  return (await import(pathToFileURL(file).href)).moveFor(...args);
}

test('a card that fits moves nothing', async () => {
  assert.equal(await moveFor([16, 200], 300, 16, null), 0);
  assert.equal(await moveFor([100, 284], 300, 16, [-50, 900]), 0);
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
