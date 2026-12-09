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
// accordion has six panels or fewer. The tabs behaviour draws its narrow
// screen accordion with the same function, `disclose`.

let next = 0;

/**
 * Put a disclosure button in `heading` controlling `panel`, and return it.
 * `labelled` makes the panel a region named by the button.
 */
export function disclose(heading, panel, open, labelled, onToggle) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "spread-accordion__toggle";
  if (!panel.id) panel.id = `display-accordion-${next++}`;
  button.id = `${panel.id}-button`;
  button.setAttribute("aria-controls", panel.id);
  button.setAttribute("aria-expanded", String(open));
  button.append(...heading.childNodes);
  heading.append(button);
  if (labelled) {
    panel.setAttribute("role", "region");
    panel.setAttribute("aria-labelledby", button.id);
  }
  panel.hidden = !open;
  button.addEventListener("click", () => {
    const opening = button.getAttribute("aria-expanded") !== "true";
    button.setAttribute("aria-expanded", String(opening));
    panel.hidden = !opening;
    if (onToggle) onToggle(button, opening);
  });
  return button;
}

/** Undo `disclose`: the heading gets its text back and the panel shows. */
export function undisclose(heading, panel) {
  const button = heading.querySelector(":scope > .spread-accordion__toggle");
  if (button) button.replaceWith(...button.childNodes);
  panel.hidden = false;
  panel.removeAttribute("role");
  panel.removeAttribute("aria-labelledby");
}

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

// The accordion spread.
for (const accordion of document.querySelectorAll('[data-behaviour="accordion"][data-spread]')) {
  if (accordion.dataset.enhanced) continue;
  accordion.dataset.enhanced = "true";
  const items = [...accordion.querySelectorAll(":scope > .spread-accordion__item")];
  const one = accordion.dataset.open === "one";
  const labelled = items.length <= 6;
  const buttons = [];
  const toggled = (button, opening) => {
    if (!one || !opening) return;
    for (const other of buttons) {
      if (other === button || other.getAttribute("aria-expanded") !== "true") continue;
      other.setAttribute("aria-expanded", "false");
      document.getElementById(other.getAttribute("aria-controls")).hidden = true;
    }
  };
  items.forEach((item, index) => {
    const heading = item.querySelector(".spread-accordion__heading");
    const panel = item.querySelector(".spread-accordion__panel");
    if (!heading || !panel) return;
    const open = index === 0 && accordion.dataset.firstOpen === "true";
    buttons.push(disclose(heading, panel, open, labelled, toggled));
  });
}
