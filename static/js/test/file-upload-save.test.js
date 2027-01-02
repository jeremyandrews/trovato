// An image chosen in a file widget reaches the saved item (B590).
//
// Three ways it was lost without a word, each seen in a browser:
//   - a slot "Add another" put on the page was never set up, so a file chosen
//     there was not uploaded, and its "Browse media" button did nothing;
//   - a form sent while an upload was on its way was sent without the file;
//   - a second upload started before the first one's answer spent the page's
//     single use CSRF token again, and was refused.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const read = (name) => fs.readFileSync(path.join(__dirname, '..', name), 'utf8');

function element(extra) {
  const listeners = {};
  return Object.assign({
    hidden: false,
    textContent: '',
    dataset: {},
    addEventListener: (type, fn) => { (listeners[type] = listeners[type] || []).push(fn); },
    fire: (type, event) => (listeners[type] || []).forEach((fn) => fn(event)),
    count: (type) => (listeners[type] || []).length,
    querySelector: () => null,
    insertBefore() {},
  }, extra);
}

// The widget templates/form/widget--file.html draws, empty, in `form`.
function fileWidget(form) {
  const parts = {
    'input[type="hidden"]': { value: '', form },
    '.file-upload-widget__preview': element({ hidden: true }),
    '.file-upload-widget__input': element(),
    '.file-upload-widget__file': element(),
    '.file-upload-widget__status': element(),
    '.file-upload-widget__remove': element(),
  };
  const browse = element();
  const widget = element({
    dataset: { field: 'field_gallery', maxSize: '1000000' },
    querySelector: (selector) => parts[selector] || null,
  });
  browse.closest = () => widget;
  return {
    widget,
    browse,
    parts,
    hidden: parts['input[type="hidden"]'],
    choose: (name) => parts['.file-upload-widget__file'].fire('change', {
      target: { files: [{ name, size: 10, type: 'image/png' }], value: name },
    }),
  };
}

// A page holding `widgets`, with the real scripts, whose uploads end when the
// test says so: `sent[i].answer(id)` or `sent[i].fail(message)`.
function page(widgets) {
  const listeners = {};
  const sent = [];
  const errors = [];
  const document = {
    readyState: 'complete',
    addEventListener: (type, fn) => { (listeners[type] = listeners[type] || []).push(fn); },
    dispatchEvent: (event) => (listeners[event.type] || []).forEach((fn) => fn(event)),
    querySelector: () => element({ insertAdjacentHTML() {} }),
    querySelectorAll: (selector) => {
      if (selector === '.file-upload-widget') return widgets.map((w) => w.widget);
      if (selector === '.media-picker-browse') return widgets.map((w) => w.browse);
      return [];
    },
    getElementById: () => null,
    createElement: () => element(),
  };
  const context = {
    console, document, setTimeout, clearTimeout,
    CustomEvent: class { constructor(type) { this.type = type; } },
    FormData: class { append(_, file) { this.file = file; } },
  };
  context.window = context;
  vm.createContext(context);
  vm.runInContext(read('trovato.js'), context);
  context.Trovato.announce = () => {};
  context.Trovato.showError = (error) => errors.push(error.message);
  context.Trovato.fetchJson = (url, options) => new Promise((resolve, reject) => {
    sent.push({
      url,
      name: options.body.file.name,
      answer: (id) => resolve({
        success: true, file: { id, filename: 'a.pdf', size: 1, mime_type: 'application/pdf' },
      }),
      fail: (message) => reject(new Error(message)),
    });
  });
  vm.runInContext(read('file-upload.js'), context);
  vm.runInContext(read('media-picker.js'), context);
  return { context, sent, errors, document };
}

// Press `button` on `form`: whether the browser would send it now.
function press(document, form, button) {
  const event = {
    type: 'submit', target: form, submitter: button, sent: true,
    preventDefault() { event.sent = false; },
    stopPropagation() {},
  };
  document.dispatchEvent(event);
  return event.sent;
}

const settle = () => new Promise((done) => setTimeout(done, 5));

function formOf() {
  const form = { resent: [] };
  form.requestSubmit = (button) => form.resent.push(button);
  return form;
}

test('a slot "Add another" adds uploads and browses like the first', async () => {
  const form = formOf();
  const widgets = [fileWidget(form)];
  const { context, sent } = page(widgets);

  widgets.push(fileWidget(form));
  context.Trovato.ajax.executeCommand({ command: 'append', selector: '#field_gallery-items', html: '' });

  widgets[1].choose('second.png');
  assert.equal(sent.length, 1, 'the file chosen in the added slot is uploaded');
  sent[0].answer('file-2');
  await settle();
  assert.equal(widgets[1].hidden.value, 'file-2');
  assert.equal(widgets[0].hidden.value, '');

  let opened = 0;
  context.MediaPicker.open = () => { opened += 1; };
  widgets[1].browse.fire('click', {});
  assert.equal(opened, 1, 'the added slot opens the media picker');
  assert.equal(
    widgets[0].parts['.file-upload-widget__file'].count('change'), 1,
    'the first slot is not set up twice',
  );
  assert.equal(widgets[0].browse.count('click'), 1);
});

test('a save pressed during an upload waits for it and keeps its button', async () => {
  const form = formOf();
  const widget = fileWidget(form);
  const { sent, document } = page([widget]);
  const button = { name: 'op', value: 'Save' };

  widget.choose('photo.png');
  assert.equal(press(document, form, button), false, 'held while the file is on its way');
  assert.equal(press(document, formOf(), button), true, 'another form is not held');
  await settle();
  assert.equal(form.resent.length, 0);

  sent[0].answer('file-1');
  await settle();
  assert.equal(widget.hidden.value, 'file-1');
  assert.deepEqual(form.resent, [button], 'sent once, with the button pressed');
  assert.equal(press(document, form, button), true, 'nothing holds it now');
});

test('a save does not go on without a file whose upload failed', async () => {
  const form = formOf();
  const widget = fileWidget(form);
  const { sent, errors, document } = page([widget]);

  widget.choose('photo.png');
  press(document, form, null);
  sent[0].fail('The file is not an image.');
  await settle();
  assert.deepEqual(form.resent, []);
  assert.deepEqual(errors, ['The file is not an image.'], 'and the person is told');
  assert.equal(press(document, form, null), true, 'pressed again, it is theirs to send');
});

test('two files chosen at once upload one after the other, and a save waits for both', async () => {
  const form = formOf();
  const widgets = [fileWidget(form), fileWidget(form)];
  const { sent, document } = page(widgets);

  widgets[0].choose('one.png');
  widgets[1].choose('two.png');
  press(document, form, null);
  assert.deepEqual(sent.map((s) => s.name), ['one.png']);
  sent[0].answer('file-1');
  await settle();
  assert.deepEqual(sent.map((s) => s.name), ['one.png', 'two.png']);
  assert.equal(form.resent.length, 0, 'the second is still on its way');
  sent[1].answer('file-2');
  await settle();
  assert.deepEqual(widgets.map((w) => w.hidden.value), ['file-1', 'file-2']);
  assert.equal(form.resent.length, 1);
});
