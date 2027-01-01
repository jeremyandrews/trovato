// A form with a field of sections posts the value it was given when nobody
// changed a section.
//
// compound-field.js used to write its hidden input anew at every submission,
// in its own shape: a number became text, a subfield the value did not name
// became empty, the weights were counted again. A form that was left open in
// one tab then looked changed, and put its old sections back over what another
// tab had saved. These tests run the real script against a small document and
// read the hidden input after the submission.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'compound-field.js'), 'utf8');

// As much of a document as the script asks for.
class Node {
  constructor(tag) {
    Object.assign(this, { tag, dataset: {}, children: [], parentNode: null, listeners: {} });
    Object.assign(this, { className: '', title: '', textContent: '', checked: false });
    let value = '';
    // An input's value is text, whatever it is set to.
    Object.defineProperty(this, 'value', { get: () => value, set: (v) => (value = String(v)) });
    this.classList = { add() {}, remove() {} };
  }
  setAttribute() {}
  addEventListener(type, heard) {
    (this.listeners[type] ||= []).push(heard);
  }
  fire(type, event = {}) {
    (this.listeners[type] || []).forEach((heard) => heard(event));
  }
  remove() {
    if (this.parentNode) this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1);
    this.parentNode = null;
  }
  insertBefore(child, before) {
    child.remove();
    const at = before ? this.children.indexOf(before) : this.children.length;
    this.children.splice(at, 0, child);
    child.parentNode = this;
  }
  appendChild(child) {
    this.insertBefore(child, null);
  }
  beside(step) {
    const all = this.parentNode.children;
    return all[all.indexOf(this) + step] || null;
  }
  get previousElementSibling() {
    return this.beside(-1);
  }
  get nextElementSibling() {
    return this.beside(1);
  }
  get nextSibling() {
    return this.beside(1);
  }
  // The header of a section is written as text: an element for each of its buttons.
  set innerHTML(html) {
    for (const [, name] of html.matchAll(/<button [^>]*class="([^"]+)"/g)) {
      const button = new Node('button');
      button.className = name;
      this.appendChild(button);
    }
  }
  get innerHTML() {
    return this.textContent;
  }
  querySelectorAll(selector) {
    const is = (node) =>
      selector === '[data-subfield]'
        ? 'subfield' in node.dataset
        : node.className.split(' ').includes(selector.slice(1));
    return this.children.flatMap((c) => [...(is(c) ? [c] : []), ...c.querySelectorAll(selector)]);
  }
  querySelector(selector) {
    return this.querySelectorAll(selector)[0] || null;
  }
}

const TYPES = [
  {
    machine_name: 'run',
    label: 'Run',
    fields: [
      { field_name: 'where', field_type: { Text: { max_length: null } }, label: 'Where' },
      { field_name: 'miles', field_type: 'Integer', label: 'Miles' },
      { field_name: 'wet', field_type: 'Boolean', label: 'Wet' },
    ],
  },
];

// A form holding one field of sections, whose hidden input has `value`.
function load(value) {
  const form = new Node('form');
  const container = new Node('div');
  container.className = 'compound-field';
  container.dataset = {
    field: 'field_runs',
    config: JSON.stringify({ allowed_types: ['run'] }),
    sectionTypes: JSON.stringify(TYPES),
  };
  container.closest = () => form;
  const parts = ['sections', 'value', 'add'].map((name) => {
    const part = new Node('div');
    part.className = `compound-field__${name}`;
    container.appendChild(part);
    return part;
  });
  const [sections, hidden, add] = parts;
  hidden.value = value;
  form.appendChild(container);
  const context = {
    window: {},
    confirm: () => true,
    alert: () => {},
    document: {
      readyState: 'complete',
      createElement: (tag) => new Node(tag),
      querySelectorAll: () => [container],
      addEventListener() {},
    },
  };
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  return {
    sections,
    hidden,
    add,
    submit: () => form.fire('submit', { preventDefault() {} }),
    said: () => JSON.parse(hidden.value).sections,
    input: (at, name) =>
      sections.children[at].querySelectorAll('[data-subfield]').find((i) => i.dataset.subfield === name),
    button: (at, name) => sections.children[at].querySelector(`.compound-section-editor__${name}`),
  };
}

// As another program stores it: a number, a subfield nobody gave, weights with a
// gap, a type this site no longer has.
const STORED = JSON.stringify({
  sections: [
    { type: 'run', weight: 5, data: { where: 'Assen', miles: 4 } },
    { type: 'run', weight: 2, data: { where: 'Rome', miles: 10, wet: true } },
    { type: 'swim', weight: 9, data: { far: 1 } },
  ],
});

test('sections nobody changed are posted as they came', () => {
  const page = load(STORED);
  page.submit();
  assert.equal(page.hidden.value, STORED);
  page.submit();
  assert.equal(page.hidden.value, STORED);
});

test('a value a script sets is posted, with or without an event', () => {
  const page = load(STORED);
  page.input(0, 'where').value = 'Gieten';
  page.submit();
  assert.deepEqual(
    page.said().map((s) => s.data.where),
    ['Gieten', 'Assen', undefined]
  );
  // Put back, it is what it was.
  page.input(0, 'where').value = 'Rome';
  page.submit();
  assert.equal(page.hidden.value, STORED);
});

test('a box that is ticked is posted', () => {
  const page = load(STORED);
  page.input(1, 'wet').checked = true;
  page.submit();
  assert.equal(page.said()[1].data.wet, true);
});

test('a section that is moved, dragged, removed or added is posted', () => {
  const places = (page) => page.said().map((s) => s.data.where);
  let page = load(STORED);
  page.button(1, 'move-up').fire('click');
  assert.deepEqual(places(page), ['Assen', 'Rome', undefined], 'at once');
  page.submit();
  assert.deepEqual(places(page), ['Assen', 'Rome', undefined]);

  // Dropped, with the end of the drag never heard.
  page = load(STORED);
  page.sections.insertBefore(page.sections.children[1], page.sections.children[0]);
  page.submit();
  assert.deepEqual(places(page), ['Assen', 'Rome', undefined]);

  page = load(STORED);
  page.button(0, 'remove').fire('click');
  page.submit();
  assert.deepEqual(places(page), ['Assen', undefined]);

  page = load(STORED);
  page.add.fire('click');
  page.submit();
  assert.deepEqual(places(page), ['Rome', 'Assen', undefined, '']);
});

test('a section that is replaced or moved is posted though it looks the same', () => {
  // `pace` is no subfield of the type any more: the page shows nothing of it.
  const old = (pace) => ({ type: 'run', weight: 0, data: { where: '', miles: '', wet: false, pace } });
  let page = load(JSON.stringify({ sections: [old('fast')] }));
  page.button(0, 'remove').fire('click');
  page.add.fire('click');
  page.submit();
  assert.deepEqual(page.said(), [
    { type: 'run', weight: 0, data: { where: '', miles: '', wet: false } },
  ]);

  const twins = JSON.stringify({ sections: [old('fast'), { ...old('slow'), weight: 1 }] });
  page = load(twins);
  page.button(0, 'move-down').fire('click');
  page.submit();
  assert.notEqual(page.hidden.value, twins);

  // Dragged over the other, with the end of the drag never heard.
  page = load(twins);
  const [first, second] = page.sections.children;
  const found = page.sections.querySelector;
  const event = { preventDefault() {}, dataTransfer: {}, clientY: 9 };
  first.fire('dragstart', event);
  page.sections.querySelector = () => first;
  second.getBoundingClientRect = () => ({ top: 0, height: 10 });
  second.fire('dragover', event);
  page.sections.querySelector = found;
  page.submit();
  assert.equal(page.sections.children[1], first, 'it was moved');
  assert.notEqual(page.hidden.value, twins);
});

test('a value a script writes into the hidden input itself stays', () => {
  const page = load(STORED);
  const own = JSON.stringify({ sections: [{ type: 'run', weight: 0, data: { where: 'Own' } }] });
  page.hidden.value = own;
  page.submit();
  assert.equal(page.hidden.value, own);
});

test('a field that held nothing says so, as it did', () => {
  const page = load('');
  page.submit();
  assert.deepEqual(page.said(), []);
});

test('a value that cannot be read is replaced by what the form shows, as it was', () => {
  const page = load('{"sections":');
  page.submit();
  assert.deepEqual(page.said(), []);
});

test('a section that is stored without its data is drawn, and those after it', () => {
  for (const data of [{}, { data: null }]) {
    const all = [
      { type: 'run', weight: 0, ...data },
      { type: 'run', weight: 1, data: { where: 'Rome' } },
    ];
    const page = load(JSON.stringify({ sections: all }));
    assert.equal(page.sections.children.length, 2);
    page.submit();
    assert.deepEqual(page.said(), all, 'as it came');
    page.input(1, 'where').value = 'Assen';
    page.submit();
    assert.deepEqual(
      page.said().map((s) => s.data.where),
      ['', 'Assen']
    );
  }
});
