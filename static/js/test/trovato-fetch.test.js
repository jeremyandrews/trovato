// B85b: Trovato.fetch, the one way a script talks to the site.
//
// It sends the page's CSRF token on a state-changing request, keeps the next
// one the answer carries (tokens are single use), and turns a refusal into an
// Error whose message is the server's own.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'trovato.js'), 'utf8');

// trovato.js in a page with a csrf-token meta tag holding `token`, whose
// `fetch` answers each request with the next of `answers`.
function page(token, answers) {
  const meta = { content: token, getAttribute: () => meta.content,
    setAttribute: (_, v) => { meta.content = v; } };
  const sent = [];
  const document = {
    readyState: 'complete',
    addEventListener() {},
    querySelector: (sel) => (sel.indexOf('csrf-token') !== -1 ? meta : null),
    querySelectorAll: () => [],
    getElementById: () => null,
  };
  const context = { document, Headers, Response, setTimeout, clearTimeout, console };
  context.window = context;
  context.fetch = (url, init) => {
    sent.push({ url, init });
    return Promise.resolve(answers.shift());
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  return { Trovato: context.Trovato, meta, sent };
}

function answer(status, body, headers) {
  return new Response(body === undefined ? null : JSON.stringify(body), {
    status,
    headers: Object.assign({ 'Content-Type': 'application/json' }, headers || {}),
  });
}

test('two posts in a row: the second carries the token the first answer gave', async () => {
  const { Trovato, meta, sent } = page('first-token', [
    answer(200, { ok: 1 }, { 'X-CSRF-Token': 'second-token' }),
    answer(200, { ok: 2 }, { 'X-CSRF-Token': 'third-token' }),
  ]);
  assert.equal(JSON.stringify(await Trovato.fetchJson('/api/a', { method: 'POST', json: {} })), '{"ok":1}');
  assert.equal(JSON.stringify(await Trovato.fetchJson('/api/b', { method: 'POST', json: {} })), '{"ok":2}');
  assert.equal(sent[0].init.headers.get('X-CSRF-Token'), 'first-token');
  assert.equal(sent[1].init.headers.get('X-CSRF-Token'), 'second-token');
  assert.equal(meta.content, 'third-token');
});

test('a GET sends no token', async () => {
  const { Trovato, sent } = page('a-token', [answer(200, {})]);
  await Trovato.fetch('/api/read');
  assert.equal(sent[0].init.headers.get('X-CSRF-Token'), null);
  assert.equal(sent[0].init.credentials, 'same-origin');
});

test('a refusal rejects with the JSON body\'s message, and still keeps the next token', async () => {
  const { Trovato, meta } = page('a-token', [
    answer(409, { error: 'conflict', message: 'Someone else is editing this.' },
      { 'X-CSRF-Token': 'next-token' }),
  ]);
  await assert.rejects(Trovato.fetch('/api/x', { method: 'POST' }), (error) => {
    assert.equal(error.message, 'Someone else is editing this.');
    assert.equal(error.status, 409);
    return true;
  });
  assert.equal(meta.content, 'next-token');
});

test('a caller holding its own token is handed the next one instead of the page', async () => {
  const { Trovato, meta, sent } = page('page-token', [
    answer(200, {}, { 'X-CSRF-Token': 'fresh' }),
  ]);
  let handed = null;
  await Trovato.fetch('/api/y', {
    method: 'POST', csrfToken: 'own-token', onCsrfToken: (t) => { handed = t; },
  });
  assert.equal(sent[0].init.headers.get('X-CSRF-Token'), 'own-token');
  assert.equal(handed, 'fresh');
  assert.equal(meta.content, 'page-token');
});

test('an error page that is not JSON gives a plain message with its status', () => {
  const { Trovato } = page('t', []);
  assert.equal(Trovato.errorMessage('<html>oops</html>', 502),
    'The request failed (502). Please try again.');
  assert.equal(Trovato.errorMessage({ error: { message: 'Nope.' } }, 400), 'Nope.');
});
