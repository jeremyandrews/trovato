// Kernel behaviour `accordion` (docs/design/display.md, sections 2 and 4):
// headed sections become the WAI ARIA accordion pattern. Without this
// module each is a heading over its content, open.
//
// Two kinds of markup are enhanced:
// - a lens group marked [data-behaviour="accordion"], its heading
//   `.lens-group__label`: closed at first;
// - the accordion spread, [data-behaviour="accordion"][data-spread]
//   holding `.spread-accordion__item`s, each a `.spread-accordion__heading`
//   over a `.spread-accordion__panel`: the first open when
//   `data-first-open` is "true", and opening one closes the others when
//   `data-open` is "one".
//
// Each heading keeps its level and gains a button with `aria-expanded` and
// `aria-controls`; a panel is a `region` labelled by its button when its
// accordion has six panels or fewer (`disclose.js`).

import { disclose } from "./disclose.js";

// Lens groups: one panel each, closed.
for (const group of document.querySelectorAll('[data-behaviour="accordion"]:not([data-spread])')) {
  const heading = group.querySelector(".lens-group__label");
  if (!heading || group.dataset.enhanced) continue;
  group.dataset.enhanced = "true";
  const body = document.createElement("div");
  while (heading.nextSibling) body.append(heading.nextSibling);
  group.append(body);
  disclose(heading, body, false, false);
}

// The accordion spread. `add` puts a disclosure button on an item appended
// later (a page loaded in place by `load_more`), closed, under the same
// one-open rule as the rest.
const adders = new WeakMap();

function enhanceSpread(accordion, appended) {
  if (accordion.dataset.enhanced) return;
  accordion.dataset.enhanced = "true";
  const one = accordion.dataset.open === "one";
  const buttons = [];
  const toggled = (button, opening) => {
    if (!one || !opening) return;
    for (const other of buttons) {
      if (other === button || other.getAttribute("aria-expanded") !== "true") continue;
      other.setAttribute("aria-expanded", "false");
      document.getElementById(other.getAttribute("aria-controls")).hidden = true;
    }
  };
  const add = (item, open) => {
    const heading = item.querySelector(".spread-accordion__heading");
    const panel = item.querySelector(".spread-accordion__panel");
    if (!heading || !panel || heading.querySelector(".spread-accordion__toggle")) return;
    buttons.push(disclose(heading, panel, open, false, toggled));
  };
  const items = () => [...accordion.querySelectorAll(":scope > .spread-accordion__item")];
  // A panel is a region named by its button only while there are six or
  // fewer: more regions than that crowd a screen reader's landmarks.
  const regions = () => {
    const all = items();
    for (const item of all) {
      const panel = item.querySelector(".spread-accordion__panel");
      const button = item.querySelector(".spread-accordion__toggle");
      if (!panel || !button) continue;
      if (all.length <= 6) {
        panel.setAttribute("role", "region");
        panel.setAttribute("aria-labelledby", button.id);
      } else {
        panel.removeAttribute("role");
        panel.removeAttribute("aria-labelledby");
      }
    }
  };
  items().forEach((item, index) => {
    add(item, !appended && index === 0 && accordion.dataset.firstOpen === "true");
  });
  regions();
  adders.set(accordion, (added) => {
    for (const item of added) add(item, false);
    regions();
  });
}

for (const accordion of document.querySelectorAll('[data-behaviour="accordion"][data-spread]')) {
  enhanceSpread(accordion, false);
}

// Rows appended in place: items joining an accordion here, and any
// accordion (a further group) that came with them.
document.addEventListener("display:rows-added", (event) => {
  const rows = event.detail?.rows ?? [];
  const joined = new Map();
  for (const node of rows) {
    if (!(node instanceof Element)) continue;
    if (node.matches(".spread-accordion__item")) {
      const accordion = node.parentElement;
      if (!joined.has(accordion)) joined.set(accordion, []);
      joined.get(accordion).push(node);
    }
    const fresh = node.matches('[data-behaviour="accordion"][data-spread]')
      ? [node]
      : [...node.querySelectorAll('[data-behaviour="accordion"][data-spread]')];
    for (const accordion of fresh) enhanceSpread(accordion, true);
  }
  for (const [accordion, items] of joined) adders.get(accordion)?.(items);
});
