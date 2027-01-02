// Both media pickers page the browse API by its `next` cursor. "Load more"
// asks for the page after the last one loaded, so two clicks before the first
// answer must not ask for the same page twice, an answer for an earlier
// search must not land in the grid or move the cursor, and a search with no
// results hides "Load more".
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCES = {
  front: fs.readFileSync(path.join(__dirname, '..', 'media-picker.js'), 'utf8'),
  admin: fs.readFileSync(path.join(__dirname, '..', 'admin-media-picker.js'), 'utf8'),
};

// Just enough of the DOM for the pickers: an element found by `#id` or
// `.class` is the one a script made with that id or class, and any other
// selector finds the same stand in every time.
function fakeDocument() {
  const byId = {};
  const byClass = {};
  const elsewhere = {};
  function element(tag) {
    const el = {
      tagName: tag,
      style: {},
      dataset: {},
      hidden: false,
      disabled: false,
      value: '',
      children: [],
      _text: '',
      _listeners: {},
      classList: {
        add() {},
        remove() {},
        contains: () => false,
      },
      setAttribute(name, value) {
        if (name === 'id') byId[value] = el;
        if (name === 'class') value.split(/\s+/).forEach((c) => { byClass[c] = el; });
        if (name === 'hidden') el.hidden = true;
      },
      getAttribute: () => null,
      addEventListener(type, fn) { el._listeners[type] = fn; },
      appendChild(child) { el.children.push(child); return child; },
      querySelector(selector) {
        if (selector[0] === '#' && byId[selector.slice(1)]) return byId[selector.slice(1)];
        if (selector[0] === '.' && byClass[selector.slice(1)]) return byClass[selector.slice(1)];
        if (!elsewhere[selector]) elsewhere[selector] = element('div');
        return elsewhere[selector];
      },
      querySelectorAll: () => [],
      showModal() { el.open = true; },
      close() { el.open = false; },
      get textContent() { return el._text; },
      set textContent(v) { el._text = String(v); el.children = []; },
      get innerHTML() { return el._text; },
      set innerHTML(v) { el._text = String(v); el.children = []; },
    };
    return el;
  }
  const body = element('body');
  body.classList.contains = (c) => c === 'admin';
  return {
    body,
    activeElement: null,
    createElement: element,
    addEventListener() {},
    querySelectorAll: () => [],
    readyState: "complete",
    getElementById(id) {
      if (!byId[id]) byId[id] = element('div');
      return byId[id];
    },
    find: (selector) => (selector[0] === '#' ? byId[selector.slice(1)] : byClass[selector.slice(1)]),
  };
}

// A picker in a page of its own, with a browse API whose answers the test
// gives out one at a time.
function picker(which) {
  const document = fakeDocument();
  const asked = [];
  const window = {};
  const context = vm.createContext({
    window,
    document,
    HTMLDialogElement: function () {},
    URLSearchParams,
    FormData: function () {},
    setTimeout: (fn) => { fn(); return 0; },
    clearTimeout() {},
    Array,
    Object,
    String,
    Trovato: {
      fetchJson(url) {
        if (!url.startsWith('/api/v1/media/browse')) return new Promise(() => {});
        return new Promise((resolve) => asked.push({ url, resolve }));
      },
    },
  });
  vm.runInContext(SOURCES[which], context);
  window.MediaPicker.open({ onSelect() {} });
  const grid = document.find(which === 'front' ? '#media-picker-grid' : '#admin-picker-grid');
  return { asked, grid, document, which };
}

function moreOf(document, which) {
  if (which === 'admin') return document.find('.admin-picker__more');
  // The overlay is the element appended to the body.
  return document.body.children[0].querySelector('.media-picker-load-more');
}

function clickMore(p) {
  moreOf(p.document, p.which)._listeners.click();
}

function answer(entries, next) {
  return {
    data: entries.map((name) => ({
      id: name,
      filename: name + '.txt',
      mime_type: 'text/plain',
      url: '/files/' + name,
      thumbnail_url: null,
    })),
    next,
  };
}

const settle = () => new Promise((resolve) => setImmediate(resolve));

for (const which of ['front', 'admin']) {
  test(`${which} picker: two clicks on Load more ask for the page after once`, async () => {
    const p = picker(which);
    assert.equal(p.asked.length, 1, 'the first page is asked for');
    p.asked[0].resolve(answer(['a', 'b'], 'cursor-b'));
    await settle();
    assert.equal(moreOf(p.document, which).hidden, false, 'Load more is offered');

    clickMore(p);
    clickMore(p);
    assert.equal(p.asked.length, 2, 'the second click waits for the first');
    assert.match(p.asked[1].url, /after=cursor-b/);
    p.asked[1].resolve(answer(['c'], null));
    await settle();
    assert.equal(p.grid.children.length, 3, 'each file once');
    assert.equal(moreOf(p.document, which).hidden, true, 'the last page hides Load more');
  });

  test(`${which} picker: an answer for an earlier search is left out`, async () => {
    const p = picker(which);
    p.asked[0].resolve(answer(['a'], 'cursor-a'));
    await settle();
    clickMore(p);
    assert.equal(p.asked.length, 2);
    // A new search before the page after answers.
    const search = which === 'front'
      ? p.document.body.children[0].querySelector('.media-picker-search')
      : p.document.find('#admin-picker-q');
    search.value = 'boat';
    search._listeners.input.call(search);
    assert.equal(p.asked.length, 3);
    assert.match(p.asked[2].url, /q=boat/);
    assert.doesNotMatch(p.asked[2].url, /after=/, 'a new search starts at the first page');
    p.asked[2].resolve(answer(['boat'], 'cursor-boat'));
    await settle();
    // The earlier search's page after comes in late.
    p.asked[1].resolve(answer(['stale'], 'cursor-stale'));
    await settle();
    assert.equal(p.grid.children.length, 1, 'only the new search is shown');
    clickMore(p);
    assert.equal(p.asked.length, 4);
    assert.match(p.asked[3].url, /after=cursor-boat/, 'the cursor is the new search\'s');
  });

  test(`${which} picker: a search with no results hides Load more`, async () => {
    const p = picker(which);
    p.asked[0].resolve(answer(['a'], 'cursor-a'));
    await settle();
    assert.equal(moreOf(p.document, which).hidden, false);
    const search = which === 'front'
      ? p.document.body.children[0].querySelector('.media-picker-search')
      : p.document.find('#admin-picker-q');
    search.value = 'nothing';
    search._listeners.input.call(search);
    p.asked[1].resolve(answer([], null));
    await settle();
    assert.equal(moreOf(p.document, which).hidden, true);
  });
}
