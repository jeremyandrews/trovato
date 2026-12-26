// The `map` kernel behaviour's reading of a place's stored route
// (static/js/behaviours/map.js; docs/design/display.md, "Driving routes"): a
// plugin's page writes the data itself, so the module checks it as the kernel
// does (crates/kernel/src/display/route.rs).
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

async function readRoute(data) {
  globalThis.window = { matchMedia: () => ({ matches: false }) };
  globalThis.document = { readyState: 'complete', querySelectorAll: () => [], addEventListener() {} };
  const file = path.join(__dirname, '..', 'behaviours', 'map.js');
  return (await import(pathToFileURL(file).href)).readRoute(data);
}

const line = (coordinates, type = 'LineString') => JSON.stringify({ type, coordinates });
const two = [[11.0436, 43.4703], [10.8609, 43.4022]];

test('a route is its points, latitude first, and its time', async () => {
  assert.deepEqual(await readRoute({ route: line(two), routeMinutes: '45' }), {
    points: [[43.4703, 11.0436], [43.4022, 10.8609]],
    label: 'About 45 min by car',
  });
});

test('hours, minutes and distance', async () => {
  const label = async (routeMinutes, routeDistance) => (await readRoute({ route: line(two), routeMinutes, routeDistance })).label;
  assert.equal(await label('70'), 'About 1 h 10 min by car');
  assert.equal(await label('120'), 'About 2 h by car');
  assert.equal(await label('59.6'), 'About 1 h by car');
  assert.equal(await label('0.2'), 'About 1 min by car');
  assert.equal(await label('70', '61.6'), 'About 1 h 10 min by car, 62 km');
});

test('what the kernel would leave out is no route', async () => {
  for (const [why, data] of [
    ['no route', { routeMinutes: '45' }],
    ['no minutes', { route: line(two) }],
    ['more than a week', { route: line(two), routeMinutes: '10081' }],
    ['not JSON', { route: 'x', routeMinutes: '45' }],
    ['null', { route: 'null', routeMinutes: '45' }],
    ['another type', { route: line(two, 'MultiPoint'), routeMinutes: '45' }],
    ['one point', { route: line([two[0]]), routeMinutes: '45' }],
    ['out of range', { route: line([[35.68, 139.76], [35.7, 139.8]]), routeMinutes: '45' }],
    ['not numbers', { route: line([['11', 43], [11, 43]]), routeMinutes: '45' }],
    ['too many points', { route: line(Array(2001).fill(two[0])), routeMinutes: '45' }],
  ]) {
    assert.equal(await readRoute(data), null, why);
  }
});
