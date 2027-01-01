// A form with a block editor posts the blocks it was given when nobody changed
// them.
//
// Every submission asks the editor for its blocks and writes them into the
// hidden input. The editor says them in its own way: it leaves out a block it
// finds empty, fills in what a tool knows and the stored block does not, and
// counts the weights again. A form that was left open in one tab then looked
// changed, and put its old blocks back over what another tab had saved. These
// tests run the real script with an editor that does the same.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'block-editor.js'), 'utf8');

const settle = (ms = 5) => new Promise((resolve) => setTimeout(resolve, ms));

// A form holding one block editor, whose hidden input has `value`. `ready` and `save`
// stand for what the editor's own promises do.
function load(value, { ready = () => Promise.resolve(), save = (said) => Promise.resolve(said) } = {}) {
  let editor;
  class EditorJS {
    constructor(config) {
      editor = this;
      this.config = config;
      this.blocks = config.data.blocks;
      this.isReady = ready();
    }
    save() {
      const blocks = this.blocks
        .filter((block) => block.data.text !== '')
        .map(({ id, type, data }) => ({ id, type, data: { ...data, level: data.level || 2 } }));
      return save({ time: Date.now(), blocks });
    }
  }
  const hidden = { value };
  const container = { dataset: { blockEditorInput: 'field_body' }, parentElement: null };
  const sent = [];
  const listeners = [];
  const form = {
    addEventListener: (type, heard) => type === 'submit' && listeners.push(heard),
    querySelectorAll: () => [container],
    querySelector: () => hidden,
    requestSubmit: () => sent.push(hidden.value),
  };
  const context = {
    setTimeout,
    clearTimeout,
    console: { error() {}, log() {} },
    window: {},
    EditorJS,
    Trovato: { fetchJson: () => Promise.resolve(null) },
    document: {
      readyState: 'complete',
      querySelectorAll: (selector) => (selector === 'form' ? [form] : [container]),
      querySelector: () => hidden,
      addEventListener() {},
    },
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  return {
    hidden,
    editor,
    // What the browser sends once the editors were asked.
    submit: async () => {
      listeners[0]({ submitter: null, preventDefault() {} });
      await settle();
      listeners[0]({ submitter: null, preventDefault() {} });
      return sent.at(-1);
    },
  };
}

const STORED = JSON.stringify([
  { type: 'header', weight: 4, data: { text: 'Runs' } },
  { type: 'paragraph', weight: 9, data: { text: '' } },
]);
const texts = (value) => JSON.parse(value).map((block) => block.data.text);

test('blocks nobody changed are posted as they came', async () => {
  const page = load(STORED);
  await settle();
  assert.equal(await page.submit(), STORED);
  assert.equal(await page.submit(), STORED);
});

test('a change is posted, whether or not the editor told of it', async () => {
  const page = load(STORED);
  await settle();
  page.editor.blocks = [{ id: 'a', type: 'header', data: { text: 'Walks' } }];
  assert.deepEqual(texts(await page.submit()), ['Walks']);
});

test('a change the editor tells of is written before the form is sent', async () => {
  const page = load(STORED);
  await settle();
  page.editor.blocks = [{ id: 'a', type: 'header', data: { text: 'Walks' } }];
  page.editor.config.onChange();
  await settle(320);
  assert.deepEqual(texts(page.hidden.value), ['Walks']);
});

test('a change made before the editor first said its blocks is posted', async () => {
  // The editor tells of a change a while after it, here on either side of its answer.
  for (const early of [true, false]) {
    let begin;
    const page = load(STORED, { ready: () => new Promise((resolve) => (begin = resolve)) });
    page.editor.blocks = [{ id: 'a', type: 'header', data: { text: 'Walks' } }];
    if (early) page.editor.config.onChange();
    begin();
    await settle();
    if (!early) page.editor.config.onChange();
    assert.deepEqual(texts(await page.submit()), ['Walks']);
  }
});

test('without the first blocks to compare with, they are posted as they are', async () => {
  let asked = 0;
  const save = (said) => (asked++ === 0 ? Promise.reject(new Error('no')) : Promise.resolve(said));
  const page = load(STORED, { save });
  await settle();
  assert.deepEqual(texts(await page.submit()), ['Runs']);
  assert.equal(JSON.parse(page.hidden.value)[0].weight, 0);
});

test('a value a script writes into the hidden input itself stays', async () => {
  const page = load(STORED);
  await settle();
  const own = JSON.stringify([{ type: 'header', weight: 0, data: { text: 'Own' } }]);
  page.hidden.value = own;
  assert.equal(await page.submit(), own);
});

test('a field that held nothing says so, as it did', async () => {
  const page = load('');
  await settle();
  assert.equal(await page.submit(), '[]');
});
