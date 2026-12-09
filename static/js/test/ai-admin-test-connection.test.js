// The AI provider list's Test button posts a URL-encoded form.
//
// The test route reads `Form<...>`, which refuses any body that is not
// `application/x-www-form-urlencoded`. ai-admin.js posted `new FormData(form)`,
// which fetch sends as multipart/form-data, so every test answered "Form
// requests must have `Content-Type: application/x-www-form-urlencoded`" and
// "Latency: undefinedms". This runs the real click handler against a fake
// button and checks the body it hands to Trovato.fetchJson.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'ai-admin.js'), 'utf8');

// Run the script against a fake Test button whose route answers `responses`
// in turn. Returns the requests made, the result nodes and a click function
// that resolves once the answer has been shown.
function setup(responses) {
  const requests = [];
  const node = () => ({ textContent: '', style: {} });
  const nodes = {
    'test-result': node(),
    'test-message': node(),
    'test-latency': node(),
    'ai-i18n': {
      textContent: JSON.stringify({
        invalid_request: 'Invalid request (translated).',
        testing_connection: 'Testing...',
        latency_template: 'Latency: {ms}ms',
        request_failed_template: 'Request failed: {error}',
      }),
    },
  };
  let onClick;
  // FormData as a browser builds it from the form: its entries in order.
  class FakeFormData {
    constructor(form) {
      this.entries = form.fields.map((f) => [f.name, f.value]);
    }
    [Symbol.iterator]() {
      return this.entries[Symbol.iterator]();
    }
  }
  const fields = [
    { name: '_token', value: 'abc' },
    { name: '_form_build_id', value: 'xyz' },
  ];
  const button = {
    form: {
      fields,
      querySelector: (selector) =>
        selector === '[name=_token]' ? fields[0] : null,
    },
    formAction: '/admin/system/ai-providers/p1/test',
    addEventListener(type, fn) {
      if (type === 'click') onClick = fn;
    },
  };
  const context = {
    FormData: FakeFormData,
    URLSearchParams,
    document: {
      getElementById: (id) => nodes[id] || null,
      querySelectorAll: (selector) => (selector === '.js-test-connection' ? [button] : []),
    },
    Trovato: {
      fetchJson(url, options) {
        requests.push({ url, options });
        return Promise.resolve(responses[requests.length - 1]);
      },
    },
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  assert.ok(onClick, 'the script binds the Test button');
  const click = async () => {
    onClick({ preventDefault() {} });
    await new Promise((resolve) => setImmediate(resolve));
  };
  return { requests, nodes, fields, click };
}

test('the Test button posts the form URL-encoded', async () => {
  const { requests, nodes, click } = setup([{ success: true, message: 'ok', latency_ms: 12 }]);
  await click();

  assert.equal(requests.length, 1);
  const { url, options } = requests[0];
  assert.equal(url, '/admin/system/ai-providers/p1/test');
  assert.equal(options.method, 'POST');
  assert.ok(
    options.body instanceof URLSearchParams,
    'a URLSearchParams body, which fetch sends as application/x-www-form-urlencoded'
  );
  assert.equal(options.body.toString(), '_token=abc&_form_build_id=xyz');
  assert.equal(nodes['test-latency'].textContent, 'Latency: 12ms');
});

test('a response without a numeric latency never prints undefinedms', async () => {
  for (const answer of [
    { success: false, message: 'refused' },
    { success: false, message: 'refused', latency_ms: null },
    { success: false, message: 'refused', latency_ms: '12' },
  ]) {
    const { nodes, click } = setup([answer]);
    await click();
    assert.equal(nodes['test-latency'].textContent, '', JSON.stringify(answer));
    assert.match(nodes['test-message'].textContent, /refused/);
  }
});

test('the refusal code shows the translated message', async () => {
  const { nodes, click } = setup([
    { success: false, code: 'invalid_request', message: 'Invalid request.', latency_ms: 0 },
  ]);
  await click();
  assert.match(nodes['test-message'].textContent, /Invalid request \(translated\)\./);
});

test('the fresh token an answer carries is used by the next click', async () => {
  const { requests, fields, click } = setup([
    { success: true, message: 'ok', latency_ms: 1, csrf_token: 'fresh' },
    { success: true, message: 'ok', latency_ms: 1, csrf_token: 'fresher' },
  ]);
  await click();
  await click();
  assert.equal(requests[0].options.body.get('_token'), 'abc');
  assert.equal(requests[1].options.body.get('_token'), 'fresh');
  assert.equal(fields[0].value, 'fresher');
});
