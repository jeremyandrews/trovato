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

test('the Test button posts the form URL-encoded', async () => {
  const requests = [];
  const node = () => ({ textContent: '', style: {} });
  const nodes = {
    'test-result': node(),
    'test-message': node(),
    'test-latency': node(),
    'ai-i18n': {
      textContent: JSON.stringify({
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
      this.entries = form.fields;
    }
    [Symbol.iterator]() {
      return this.entries[Symbol.iterator]();
    }
  }
  const button = {
    form: { fields: [['_token', 'abc'], ['_form_build_id', 'xyz']] },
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
        return Promise.resolve({ success: true, message: 'ok', latency_ms: 12 });
      },
    },
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  assert.ok(onClick, 'the script binds the Test button');

  onClick({ preventDefault() {} });
  await new Promise((resolve) => setImmediate(resolve));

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
