// A form with a block editor submits with the button that was pressed.
//
// block-editor.js holds a form's submission until every editor has written its
// blocks into the hidden input, then submits again. It used to submit again
// with form.submit(), which sends no submit button, so the server could not
// tell Preview from Save: Preview on a content form with a Blocks field saved
// and published the item. Its first replacement called requestSubmit() in the
// promise callback, which can run while the first submission is still being
// dispatched; the browser drops that call, so the first Save did nothing. These tests run the real handler against a fake
// form and check what the second submission carries.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'block-editor.js'), 'utf8');

// A form holding one block editor, whose save() resolves when `release` runs.
function load({ requestSubmit = true, failSave = false } = {}) {
  let release;
  const saved = new Promise((resolve, reject) => {
    release = () => (failSave ? reject(new Error('save failed')) : resolve({ blocks: [] }));
  });
  const hidden = { value: '' };
  const container = {
    dataset: { blockEditorInput: 'field_description' },
    _editorInstance: { save: () => saved },
  };
  const calls = [];
  const listeners = [];
  const form = {
    addEventListener(type, fn) {
      if (type === 'submit') listeners.push(fn);
    },
    querySelectorAll: (selector) => (selector === '[data-block-editor]' ? [container] : []),
    querySelector: (selector) =>
      selector === 'input[name="field_description"]' ? hidden : null,
    submit() {
      calls.push({ via: 'submit' });
    },
  };
  if (requestSubmit) {
    form.requestSubmit = (submitter) => calls.push({ via: 'requestSubmit', submitter });
  }
  const context = {
    setTimeout,
    console: { error() {}, log() {} },
    window: {},
    document: {
      readyState: 'complete',
      querySelectorAll: (selector) => (selector === 'form' ? [form] : []),
      querySelector: () => null,
      addEventListener() {},
    },
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  assert.equal(listeners.length, 1, 'the script binds one submit handler to the form');

  // Fire the handler the way a browser does, returning whether it held the submission.
  const fire = (submitter) => {
    let prevented = false;
    listeners[0]({ submitter, preventDefault: () => (prevented = true) });
    return prevented;
  };
  return { fire, release, calls, hidden };
}

// Past the resubmit, which runs in a task of its own.
const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

test('the second submission carries the button that was pressed', async () => {
  const { fire, release, calls, hidden } = load();
  const preview = { name: 'op', value: 'Preview' };

  assert.equal(fire(preview), true, 'the first submission waits for the editors');
  release();
  await settle();

  assert.deepEqual(calls, [{ via: 'requestSubmit', submitter: preview }]);
  assert.equal(hidden.value, '[]', 'the editor wrote its blocks before the submission');
});

test('the second submission goes through without being held again', async () => {
  const { fire, release, calls } = load();
  const save = { name: 'op', value: 'Save' };

  fire(save);
  release();
  await settle();
  assert.equal(calls.length, 1);

  // The browser fires the handler again for requestSubmit().
  assert.equal(fire(save), false, 'the resubmission is not prevented');
  assert.equal(calls.length, 1, 'and does not submit a third time');

  // A later submission is held again, so a second save also waits for the editors.
  assert.equal(fire(save), true);
});

test('a failed editor save still submits with the pressed button', async () => {
  const { fire, release, calls } = load({ failSave: true });
  const preview = { name: 'op', value: 'Preview' };

  fire(preview);
  release();
  await settle();

  assert.deepEqual(calls, [{ via: 'requestSubmit', submitter: preview }]);
});

test('a browser without requestSubmit falls back to submit()', async () => {
  const { fire, release, calls } = load({ requestSubmit: false });

  fire({ name: 'op', value: 'Save' });
  release();
  await settle();

  assert.deepEqual(calls, [{ via: 'submit' }]);
});

test('the resubmission waits for a task of its own, not a microtask', async () => {
  // A browser drops requestSubmit() made while the first submission is still
  // being dispatched, and an editor whose save has already settled resolves
  // in a microtask inside that dispatch. So the resubmission must not happen
  // until the microtasks queued by the first submission have all run.
  const { fire, release, calls } = load();
  const save = { name: 'op', value: 'Save' };

  release();
  fire(save);
  for (let i = 0; i < 10; i++) await Promise.resolve();
  assert.deepEqual(calls, [], 'nothing resubmits during the first dispatch');

  await settle();
  assert.deepEqual(calls, [{ via: 'requestSubmit', submitter: save }]);
});
