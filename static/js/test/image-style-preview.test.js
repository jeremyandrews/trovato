// The image style editor's live preview (static/js/image-style-preview.js).
//
// The preview draws the sample image through the effects the form holds.
// These tests run the real script against a fake form and check the image's
// address and whether it is shown.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'image-style-preview.js'), 'utf8');

// An editor with `slots` effect slots, the first holding `scale` 400 wide.
function editor(slots = 4) {
  const fields = { output_format: { value: 'webp' } };
  for (let n = 1; n <= slots; n += 1) {
    fields[`effect_${n}_type`] = { value: '' };
    fields[`effect_${n}_width`] = { value: '' };
    fields[`effect_${n}_height`] = { value: '' };
  }
  fields.effect_1_type.value = 'scale';
  fields.effect_1_width.value = '400';
  const handlers = {};
  const imageHandlers = {};
  // Setting `src`, even to the address it holds, makes the browser load it
  // again and fire `load` (HTML, "update the image data").
  let src = '';
  let loads = 0;
  const image = {
    hidden: true,
    get src() {
      return src;
    },
    set src(value) {
      src = value;
      loads += 1;
    },
    addEventListener(type, fn) {
      imageHandlers[type] = fn;
    },
  };
  const form = {
    elements: { namedItem: (name) => fields[name] || null },
    addEventListener(type, fn) {
      handlers[type] = fn;
    },
  };
  const panel = { getAttribute: (name) => (name === 'data-preview-base' ? '/preview' : null) };
  const context = {
    JSON,
    Number,
    String,
    encodeURIComponent,
    window: { setTimeout: () => 0, clearTimeout() {} },
    document: {
      querySelector: () => panel,
      getElementById: (id) =>
        ({ 'image-style-live': image, 'image-style-live-status': { textContent: '' }, image_style_form: form })[id],
    },
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  const change = () => {
    const before = loads;
    handlers.change();
    if (loads !== before) imageHandlers.load();
  };
  imageHandlers.load();
  return { fields, image, change };
}

const chain = (src) => JSON.parse(decodeURIComponent(src.split('effects=')[1]));

test('clearing every effect and restoring them shows the preview again', () => {
  const { fields, image, change } = editor();
  const first = image.src;
  assert.ok(first.startsWith('/preview?effects='));
  assert.equal(image.hidden, false);

  fields.effect_1_type.value = '';
  change();
  assert.equal(image.hidden, true, 'nothing to draw: hidden');

  fields.effect_1_type.value = 'scale';
  change();
  assert.equal(image.src, first);
  assert.equal(image.hidden, false, 'the same chain restored is drawn again');
});

test('every slot the form draws is read, beyond the first four', () => {
  const { fields, image, change } = editor(5);
  fields.effect_5_type.value = 'desaturate';
  change();
  assert.deepEqual(
    chain(image.src).map((e) => e.type),
    ['scale', 'desaturate'],
  );
  assert.equal(chain(image.src)[1].output_format, 'webp');
});
