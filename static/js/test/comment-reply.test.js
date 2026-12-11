// The Reply links of a comment thread, bound by comment-reply.js.
//
// A Reply link sits in its comment's footer, however deep the comment's list
// is nested (templates/elements/comments.html). Clicking one points the
// comment form at that comment and puts the cursor in the body; Cancel points
// it back at the item. These tests run the real script against a fake page.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'comment-reply.js'), 'utf8');

function element(attributes = {}) {
  const listeners = {};
  return {
    hidden: true,
    value: '',
    textContent: '',
    focused: false,
    getAttribute: (name) => attributes[name] ?? null,
    addEventListener(type, fn) {
      listeners[type] = fn;
    },
    focus() {
      this.focused = true;
    },
    click() {
      listeners.click.call(this, { preventDefault() {} });
    },
  };
}

// A thread whose Reply links answer `ids`, and the form they point.
function load(ids) {
  const parent = element();
  const body = element();
  const form = {
    querySelector: (selector) =>
      ({ '[name="parent_id"]': parent, '[name="body"]': body })[selector] || null,
  };
  const links = ids.map((id) => element({ 'data-parent-id': id }));
  const cancel = element();
  const replying = element();
  const replyParent = element();
  const context = {
    document: {
      querySelector: (selector) => (selector === '[data-comment-form]' ? form : null),
      querySelectorAll: (selector) =>
        ({ '.comment__reply-link': links, '.cancel-reply': [cancel] })[selector] || [],
      getElementById: (id) => ({ 'replying-to': replying, 'reply-parent-id': replyParent })[id],
    },
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  return { parent, body, links, cancel, replying, replyParent };
}

test('a Reply link points the form at its own comment, however deep', () => {
  const page = load(['0193a5a0-aaaa', '0193a5a0-bbbb-deep']);
  page.links[1].click();
  assert.equal(page.parent.value, '0193a5a0-bbbb-deep');
  assert.equal(page.replyParent.textContent, '#0193a5a0');
  assert.equal(page.replying.hidden, false);
  assert.equal(page.body.focused, true);
});

test('Cancel points the form back at the item', () => {
  const page = load(['0193a5a0-aaaa']);
  page.links[0].click();
  page.cancel.click();
  assert.equal(page.parent.value, '');
  assert.equal(page.replying.hidden, true);
});
