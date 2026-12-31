// The comment form, posted as JSON by comment-post.js.
//
// A comment needs a subject or a body. The script posts what was typed in
// both fields: a subject alone is a comment, and a subject typed beside a body
// has to reach the server with it. With neither, it stands aside and the form
// posts normally, so the page comes back saying why. These tests run the real
// handler against a fake form and check what it sends.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'comment-post.js'), 'utf8');

// A comment form holding `subject` and `body`; returns how to submit it and
// what the script sent.
function load({ subject = '', body = '', added = false } = {}) {
  const sent = [];
  const listeners = [];
  const fields = {
    '[name="body"]': { value: body },
    '[name="subject"]': { value: subject },
    '[name="parent_id"]': { value: '' },
    '[data-comment-status]': { textContent: '' },
    'button[name="op"]': { disabled: false },
  };
  const form = {
    addEventListener(type, fn) {
      if (type === 'submit') listeners.push(fn);
    },
    querySelector: (selector) => fields[selector] || null,
    getAttribute: (name) => {
      if (name === 'data-comment-fields') return added ? '' : null;
      return name === 'action' ? '/api/v1/item/1/comments' : null;
    },
    reset() {},
    submit() {},
  };
  const context = {
    window: { location: { assign() {} } },
    document: { querySelector: (selector) => (selector === '[data-comment-form]' ? form : null) },
    encodeURIComponent,
  };
  context.Trovato = {
    csrfToken: () => 'token',
    fetchJson(url, options) {
      sent.push({ url, json: options.json });
      // Never settles: what was sent is all these tests look at.
      return new Promise(() => {});
    },
  };
  context.window.Trovato = context.Trovato;
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  if (added) return { listeners };
  assert.equal(listeners.length, 1, 'the script binds one submit handler to the form');

  // Submit with the Post button, returning whether the script took it over.
  const submit = () => {
    let prevented = false;
    listeners[0]({ submitter: { name: 'op' }, preventDefault: () => (prevented = true) });
    return prevented;
  };
  return { submit, sent };
}

test('a subject alone is posted, with an empty body', () => {
  const { submit, sent } = load({ subject: 'Only a subject' });
  assert.equal(submit(), true, 'the script posts it');
  assert.equal(sent.length, 1);
  assert.equal(sent[0].json.subject, 'Only a subject');
  assert.equal(sent[0].json.body, '');
});

test('a subject typed beside a body is posted with it', () => {
  const { submit, sent } = load({ subject: 'A subject', body: 'A body' });
  assert.equal(submit(), true);
  assert.equal(sent[0].json.subject, 'A subject');
  assert.equal(sent[0].json.body, 'A body');
});

test('a body alone is posted with no subject key', () => {
  const { submit, sent } = load({ subject: '   ', body: 'A body' });
  assert.equal(submit(), true);
  assert.equal(sent[0].json.body, 'A body');
  assert.equal('subject' in sent[0].json, false);
});

test('neither is left to the form, which comes back saying why', () => {
  const { submit, sent } = load({ subject: ' ', body: ' \n ' });
  assert.equal(submit(), false, 'the browser posts the form itself');
  assert.equal(sent.length, 0);
});

test('a form with the fields a comment type adds is left to the browser', () => {
  const { listeners } = load({ body: 'A body', added: true });
  assert.equal(listeners.length, 0, 'the script binds nothing to it');
});
