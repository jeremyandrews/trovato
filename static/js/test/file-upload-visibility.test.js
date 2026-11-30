// The file widget's preview and chooser panels must never both disappear.
//
// The admin stylesheet enforces `[hidden] { display: none !important; }`, so
// an element the template marked `hidden` stays hidden no matter what inline
// `style.display` a script sets afterward. file-upload.js and media-picker.js
// used to toggle visibility with `style.display`, which left the panel the
// template started as `hidden` stuck hidden once the other panel's `hidden`
// attribute swapped in to replace it: selecting a file, or removing one,
// could leave both the preview and the chooser invisible. The fix toggles the
// `hidden` property itself. These tests exercise an initially empty widget
// (upload, then media-picker selection) and an initially populated one
// (remove), each starting with the same `hidden` attribute the template
// renders.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const FILE_UPLOAD_SOURCE = fs.readFileSync(path.join(__dirname, '..', 'file-upload.js'), 'utf8');
const MEDIA_PICKER_SOURCE = fs.readFileSync(path.join(__dirname, '..', 'media-picker.js'), 'utf8');

// A `[hidden]` element as the real DOM exposes it: the IDL property mirrors
// the attribute, so reading `.hidden` after a script sets it is exactly what
// the `[hidden] { display: none !important; }` CSS rule keys off.
function fakeElement(initiallyHidden) {
  const el = {
    hidden: initiallyHidden,
    style: {},
    _listeners: {},
    addEventListener(type, fn) {
      el._listeners[type] = fn;
    },
    querySelector(selector) {
      return el._children && el._children[selector] ? el._children[selector] : null;
    },
    querySelectorAll() {
      return [];
    },
    insertBefore() {},
    remove() {},
  };
  return el;
}

// Renders exactly what templates/form/widget--file.html produces: the
// initially inactive panel (preview when empty, chooser when populated)
// starts with `hidden` set; the other does not.
function widgetElements(hasFile) {
  const hiddenInput = { value: hasFile ? 'existing-file-id' : '' };
  const previewDiv = fakeElement(!hasFile);
  const inputDiv = fakeElement(hasFile);
  const fileInput = fakeElement(false);
  const statusSpan = { textContent: '', className: '' };
  const removeBtn = fakeElement(false);

  previewDiv._children = {
    '.file-upload-widget__filename': { textContent: '' },
    '.file-upload-widget__image': null,
  };

  const widget = {
    dataset: { field: 'field_file' },
    querySelector(selector) {
      return (
        {
          'input[type="hidden"]': hiddenInput,
          '.file-upload-widget__preview': previewDiv,
          '.file-upload-widget__input': inputDiv,
          '.file-upload-widget__file': fileInput,
          '.file-upload-widget__status': statusSpan,
          '.file-upload-widget__remove': removeBtn,
        }[selector] || null
      );
    },
  };

  return { widget, hiddenInput, previewDiv, inputDiv, fileInput, removeBtn };
}

function loadFileUpload(widget) {
  const context = {
    console,
    FormData,
    document: {
      readyState: 'complete',
      addEventListener() {},
      querySelectorAll: (selector) => (selector === '.file-upload-widget' ? [widget] : []),
    },
    window: { trovatoText: null },
    Trovato: { fetchJson: () => Promise.resolve({ success: true, file: { id: 'new-id', filename: 'a.pdf', size: 1, mime_type: 'application/pdf', url: '/f/a.pdf' } }) },
  };
  context.window.Trovato = context.Trovato;
  vm.createContext(context);
  vm.runInContext(FILE_UPLOAD_SOURCE, context);
  return context;
}

test('selecting a file reveals the preview and hides the chooser (initially empty widget)', async () => {
  const { widget, fileInput, previewDiv, inputDiv } = widgetElements(false);
  assert.equal(previewDiv.hidden, true, 'starts hidden, as the template renders it');
  assert.equal(inputDiv.hidden, false);

  loadFileUpload(widget);

  fileInput._listeners.change({ target: { files: [{ size: 10, name: 'a.pdf' }], value: '' } });
  // uploadFile's fetch resolves asynchronously.
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();

  assert.equal(previewDiv.hidden, false, 'the preview must become visible');
  assert.equal(inputDiv.hidden, true, 'the chooser must hide, not both panels showing');
});

test('removing an initially attached file reveals the chooser and hides the preview', () => {
  const { widget, removeBtn, previewDiv, inputDiv } = widgetElements(true);
  assert.equal(previewDiv.hidden, false, 'starts visible, as the template renders a populated widget');
  assert.equal(inputDiv.hidden, true);

  loadFileUpload(widget);

  removeBtn._listeners.click();

  assert.equal(inputDiv.hidden, false, 'the chooser must become visible again');
  assert.equal(previewDiv.hidden, true, 'the preview must hide, not both panels showing');
});

test('picking a file from the media picker reveals the preview and hides the chooser', () => {
  const { widget, previewDiv, inputDiv } = widgetElements(false);
  previewDiv.closest = () => widget;
  const browseBtn = fakeElement(false);
  browseBtn.dataset = { target: 'field_file' };
  browseBtn.closest = (selector) => (selector === '.file-upload-widget' ? widget : null);

  let onSelect;
  const context = {
    console,
    document: {
      readyState: 'complete',
      addEventListener() {},
      querySelectorAll: (selector) => (selector === '.media-picker-browse' ? [browseBtn] : []),
    },
    window: {},
  };
  vm.createContext(context);
  vm.runInContext(MEDIA_PICKER_SOURCE, context);
  // The real MediaPicker.open() opens a modal and loads media over the
  // network; this test only needs the onSelect handler it would eventually
  // invoke, so it replaces open() with one that captures that callback.
  context.window.MediaPicker.open = function (opts) {
    onSelect = opts.onSelect;
  };

  browseBtn._listeners.click();
  onSelect({ id: 'picked-id', filename: 'b.pdf', mime_type: 'application/pdf', url: '/f/b.pdf' });

  assert.equal(previewDiv.hidden, false, 'the preview must become visible');
  assert.equal(inputDiv.hidden, true, 'the chooser must hide, not both panels showing');
});
