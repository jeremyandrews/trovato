// The `load_more` kernel behaviour (static/js/behaviours/load-more.js).
//
// A pager's next link marked `data-behaviour="load_more"` loads the next page
// in place. These tests run the real module against a fake page and check
// what it fetches and appends.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(
  path.join(__dirname, '..', 'behaviours', 'load-more.js'),
  'utf8',
);

// A page with one load more link to `href`; returns how to click it, settle
// its fetches, and what was fetched and appended.
function page(href = 'https://site.test/blog?page=2') {
  const fetched = [];
  const settle = [];
  const appended = [];
  const attributes = {};
  let onClick = null;
  const link = {
    href,
    dataset: { target: '#rows' },
    addEventListener(type, fn) {
      if (type === 'click') onClick = fn;
    },
    setAttribute(name, value) {
      attributes[name] = String(value);
    },
    getAttribute(name) {
      return name in attributes ? attributes[name] : name === 'href' ? href : null;
    },
    removeAttribute(name) {
      delete attributes[name];
    },
    remove() {},
  };
  const target = { append: (...rows) => appended.push(rows) };
  const nextPage = {
    querySelector: (selector) => (selector === '#rows' ? { children: ['row 3', 'row 4'] } : null),
  };
  const context = {
    URL,
    window: { location: { origin: 'https://site.test', href: 'https://site.test/blog' } },
    document: {
      baseURI: 'https://site.test/blog',
      querySelectorAll: (selector) => (selector === '[data-behaviour="load_more"]' ? [link] : []),
      querySelector: (selector) => (selector === '#rows' ? target : null),
    },
    DOMParser: class {
      parseFromString() {
        return nextPage;
      }
    },
    fetch(url) {
      fetched.push(url);
      return new Promise((resolve) => settle.push(resolve));
    },
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  assert.ok(onClick, 'the module binds a click handler to the link');
  const click = () => {
    const event = { prevented: false, preventDefault() { this.prevented = true; } };
    const done = onClick(event);
    return { event, done };
  };
  const respond = () =>
    settle.shift()({ ok: true, text: async () => '<html></html>' });
  return { click, respond, fetched, appended };
}

test('a second click while a page loads fetches and appends nothing more', async () => {
  const p = page();
  const first = p.click();
  const second = p.click();
  assert.equal(p.fetched.length, 1, 'one request');
  assert.ok(first.event.prevented && second.event.prevented, 'neither click navigates');
  p.respond();
  await first.done;
  await second.done;
  assert.equal(p.appended.length, 1, 'the next page appended once');
});

test('a link to another site is followed, not loaded in place', async () => {
  const p = page('https://elsewhere.test/blog?page=2');
  const { event } = p.click();
  assert.equal(event.prevented, false);
  assert.equal(p.fetched.length, 0);
});

test('the next page of a spread continues its list instead of adding a second', async () => {
  const appendedToList = [];
  const appendedToTarget = [];
  const list = { tagName: 'UL', className: 'spread spread--grid', append: (...rows) => appendedToList.push(...rows) };
  const row = (n) => ({ id: n, setAttribute() {}, focus() {} });
  const nextList = { tagName: 'UL', className: 'spread spread--grid', children: [row(3), row(4)] };
  let onClick = null;
  const link = {
    href: 'https://site.test/blog?page=2',
    dataset: { target: '#rows' },
    addEventListener(type, fn) { if (type === 'click') onClick = fn; },
    setAttribute() {},
    getAttribute(name) { return name === 'href' ? this.href : null; },
    removeAttribute() {},
    remove() {},
  };
  const target = { lastElementChild: list, append: (...nodes) => appendedToTarget.push(...nodes) };
  const context = {
    URL,
    window: { location: { origin: 'https://site.test', href: 'https://site.test/blog' } },
    document: {
      baseURI: 'https://site.test/blog',
      querySelectorAll: (s) => (s === '[data-behaviour="load_more"]' ? [link] : []),
      querySelector: (s) => (s === '#rows' ? target : null),
    },
    DOMParser: class {
      parseFromString() {
        return { querySelector: (s) => (s === '#rows' ? { children: [nextList] } : null) };
      }
    },
    fetch: async () => ({ ok: true, text: async () => '<html></html>' }),
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  await onClick({ preventDefault() {} });
  assert.deepEqual(appendedToList.map((r) => r.id), [3, 4], 'the rows join the last list');
  assert.equal(appendedToTarget.length, 0, 'no second list');
});

test('the result summary counts every row shown after a page is loaded', async () => {
  let onClick = null;
  const link = {
    href: 'https://site.test/blog?page=2',
    dataset: { target: '#rows' },
    addEventListener(type, fn) { if (type === 'click') onClick = fn; },
    setAttribute() {},
    getAttribute(name) { return name === 'href' ? this.href : null; },
    removeAttribute() {},
    remove() {},
  };
  const summary = {
    dataset: { from: '1', to: '2', total: '3', template: 'Showing {from} to {to} of {total}' },
    textContent: 'Showing 1 to 2 of 3',
  };
  const wrapper = (found) => ({ querySelector: () => found });
  const target = {
    append() {},
    closest: (s) => (s === '.gather-query' ? wrapper(summary) : null),
  };
  const loadedSummary = { dataset: { from: '3', to: '3', total: '3' } };
  const nextRows = {
    children: [{ setAttribute() {}, focus() {} }],
    closest: (s) => (s === '.gather-query' ? wrapper(loadedSummary) : null),
  };
  const context = {
    URL,
    window: { location: { origin: 'https://site.test', href: 'https://site.test/blog' } },
    document: {
      baseURI: 'https://site.test/blog',
      querySelectorAll: (s) => (s === '[data-behaviour="load_more"]' ? [link] : []),
      querySelector: (s) => (s === '#rows' ? target : null),
    },
    DOMParser: class {
      parseFromString() {
        return { querySelector: (s) => (s === '#rows' ? nextRows : null) };
      }
    },
    fetch: async () => ({ ok: true, text: async () => '<html></html>' }),
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  await onClick({ preventDefault() {} });
  assert.equal(summary.textContent, 'Showing 1 to 3 of 3');
  assert.equal(summary.dataset.to, '3');
});
