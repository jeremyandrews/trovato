// B284: the address a visitor lands on when Pagefind fails.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');

const { serverSearchUrl } = require(path.join(__dirname, '..', 'search-init.js'));

test('the query is kept and engine=server is added', () => {
  assert.equal(
    serverSearchUrl('https://example.com/search?q=hello+world'),
    '/search?q=hello+world&engine=server',
  );
});

test('engine=server is added once', () => {
  assert.equal(
    serverSearchUrl('https://example.com/search?q=a&engine=server'),
    '/search?q=a&engine=server',
  );
  assert.equal(
    serverSearchUrl('https://example.com/search?q=a&engine=pagefind&engine=x'),
    '/search?q=a&engine=server',
  );
});

test('other parameters and the language prefix are kept', () => {
  assert.equal(
    serverSearchUrl('https://example.com/fr/search?q=caf%C3%A9&page=2&limit=5'),
    '/fr/search?q=caf%C3%A9&page=2&limit=5&engine=server',
  );
});

test('a search with no query still gets the flag', () => {
  assert.equal(serverSearchUrl('https://example.com/search'), '/search?engine=server');
});
