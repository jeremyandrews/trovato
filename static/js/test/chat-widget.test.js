// The chat tile sends one question at a time.
//
// The server stores an answer in the session when its stream ends (BG93). A
// second question sent while the first answer still streams reads the session
// before that answer is stored and writes its own copy back after, so the
// answer is lost and the next reply answers the first question again. The
// tile's input and Send button are therefore disabled from a submit until the
// reply has finished streaming. This runs the real submit handler against a
// fake form and a chat response the test finishes by hand.
//
// Run with Node's own test runner, no packages: `node --test static/js/test/`.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'chat-widget.js'), 'utf8');

// A chat response whose body the test streams: `send(text)` delivers one
// token event, `end()` closes the stream.
function streamedResponse() {
  const encoder = new TextEncoder();
  const chunks = [];
  let waiting = null;
  const deliver = (chunk) => {
    if (waiting) {
      const resolve = waiting;
      waiting = null;
      resolve(chunk);
    } else {
      chunks.push(chunk);
    }
  };
  return {
    response: {
      body: {
        getReader: () => ({
          read: () =>
            chunks.length ? Promise.resolve(chunks.shift()) : new Promise((r) => { waiting = r; }),
        }),
      },
    },
    send(text) {
      const data = JSON.stringify({ type: 'token', text });
      deliver({ done: false, value: encoder.encode(`data: ${data}\n\n`) });
    },
    end() {
      deliver({ done: true, value: undefined });
    },
  };
}

function setup({ fail = false } = {}) {
  const requests = [];
  const element = () => ({
    textContent: '',
    innerHTML: '',
    className: '',
    classList: { add() {} },
    focus() {},
  });
  const messages = { ...element(), children: [], appendChild(child) { this.children.push(child); } };
  const button = { ...element(), type: 'submit', disabled: false };
  let onSubmit;
  const form = {
    style: {},
    querySelector: (selector) => (selector.includes('button') ? button : null),
    addEventListener(type, fn) {
      if (type === 'submit') onSubmit = fn;
    },
  };
  const input = { ...element(), value: '', disabled: false, focused: 0 };
  input.focus = () => {
    input.focused += 1;
    context.document.activeElement = input;
  };
  const body = element();
  const widget = { getAttribute: (name) => (name === 'data-machine-name' ? 'chat' : null) };
  const context = {
    TextDecoder,
    document: {
      readyState: 'complete',
      body,
      activeElement: body,
      documentElement: { lang: 'en' },
      getElementById: (id) =>
        ({ 'chat-form-chat': form, 'chat-input-chat': input, 'chat-messages-chat': messages })[id] ||
        null,
      querySelectorAll: (selector) => (selector === '.chat-widget' ? [widget] : []),
      createElement: element,
    },
    Trovato: {
      csrfToken: () => 'token',
      fetch(url, options) {
        if (fail) return Promise.reject(new Error('offline'));
        const stream = streamedResponse();
        requests.push({ url, options, stream });
        return Promise.resolve(stream.response);
      },
    },
  };
  context.window = context;
  vm.createContext(context);
  vm.runInContext(SOURCE, context);
  assert.ok(onSubmit, 'the script binds the chat form');
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  const ask = async (question) => {
    input.value = question;
    const done = onSubmit({ preventDefault() {} });
    await settle();
    return done;
  };
  return { requests, input, button, messages, ask, settle, context, element };
}

test('a second question cannot be sent while an answer streams', async () => {
  const { requests, input, button, ask, settle } = setup();

  const first = ask('first question');
  await settle();
  assert.equal(requests.length, 1);
  assert.equal(input.disabled, true, 'the input waits for the answer');
  assert.equal(button.disabled, true, 'the Send button waits for the answer');

  requests[0].stream.send('Answer to the first.');
  await settle();
  await ask('second question');
  assert.equal(requests.length, 1, 'nothing is sent while the first answer streams');

  requests[0].stream.end();
  await first;
  assert.equal(input.disabled, false, 'the input is back once the answer has ended');
  assert.equal(button.disabled, false, 'the Send button is back once the answer has ended');

  const second = ask('second question');
  await settle();
  assert.equal(requests.length, 2, 'the next question goes once the first answer is stored');
  assert.equal(JSON.parse(JSON.stringify(requests[1].options.json)).message, 'second question');
  requests[1].stream.end();
  await second;
});

test('a failed request gives the form back', async () => {
  const { input, button, ask } = setup({ fail: true });
  await ask('question');
  assert.equal(input.disabled, false);
  assert.equal(button.disabled, false);
});

test('the input takes focus back only when nothing else has it', async () => {
  // Disabled while the answer streamed, the input lost focus to the page.
  const idle = setup();
  const first = idle.ask('question');
  await idle.settle();
  idle.context.document.activeElement = idle.context.document.body;
  idle.requests[0].stream.end();
  await first;
  assert.equal(idle.input.focused, 1, 'the input is ready for the next question');

  // The visitor moved to another field while the answer streamed.
  const busy = setup();
  const second = busy.ask('question');
  await busy.settle();
  const elsewhere = busy.element();
  busy.context.document.activeElement = elsewhere;
  busy.requests[0].stream.end();
  await second;
  assert.equal(busy.input.focused, 0, 'focus stays where the visitor put it');
  assert.equal(busy.context.document.activeElement, elsewhere);
});
