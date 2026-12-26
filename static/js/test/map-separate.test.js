// The `map` kernel behaviour's `separate` (static/js/behaviours/map.js): where
// a list's pins are drawn so that none overlaps another (B628). The real
// module, over a page with no map on it.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

// The radii map.js and base.css draw with: the selected pin's, the others'.
const SELECTED = 22;
const PIN = 16;

async function separate(points) {
  globalThis.window = { matchMedia: () => ({ matches: false }) };
  globalThis.document = { readyState: 'complete', querySelectorAll: () => [], addEventListener() {} };
  const file = path.join(__dirname, '..', 'behaviours', 'map.js');
  return (await import(pathToFileURL(file).href)).separate(points);
}

/** No two pins overlap, positions rounded to pixels as they are drawn. */
function assertApart(at) {
  for (let i = 0; i < at.length; i += 1) {
    for (let j = i + 1; j < at.length; j += 1) {
      const dx = Math.abs(Math.round(at[i].x) - Math.round(at[j].x));
      const dy = Math.abs(Math.round(at[i].y) - Math.round(at[j].y));
      const need = (i === 0 ? SELECTED : PIN) + PIN;
      assert.ok(Math.hypot(dx, dy) >= need, `${i} and ${j} overlap: ${dx}, ${dy}`);
      // WCAG 2.5.8: 24 by 24 pixel targets clear of each other.
      assert.ok(Math.max(dx, dy) >= 24, `${i} and ${j}: targets ${dx}, ${dy}`);
    }
  }
}

test('pins with room stay on their places', async () => {
  const points = [{ x: 0, y: 0 }, { x: 60, y: 0 }, { x: 0, y: 90 }];
  assert.deepEqual(await separate(points), points);
});

test('the first pin stays, and one too close moves just far enough', async () => {
  const [first, second] = await separate([{ x: 100, y: 100 }, { x: 103, y: 104 }]);
  assert.deepEqual(first, { x: 100, y: 100 });
  // Straight out from the first, to 22 + 16 + 3 pixels from it.
  assert.ok(Math.abs(second.x - 124.6) < 1e-6 && Math.abs(second.y - 132.8) < 1e-6, JSON.stringify(second));
});

test('a hundred places on one point all come apart, the first on it', async () => {
  const at = await separate(Array.from({ length: 100 }, () => ({ x: 7, y: 9 })));
  assert.deepEqual(at[0], { x: 7, y: 9 });
  assertApart(at);
});

test('crowds of places come apart whatever their arrangement', async () => {
  // A fixed sequence, the same on every run.
  let seed = 628;
  const next = () => (seed = (seed * 16807) % 2147483647) / 2147483647;
  for (let round = 0; round < 40; round += 1) {
    const points = Array.from({ length: 60 }, () => ({ x: Math.round(next() * 250), y: Math.round(next() * 250) }));
    const at = await separate(points);
    assert.deepEqual(at[0], points[0]);
    assertApart(at);
  }
});
