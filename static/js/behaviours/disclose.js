// The disclosure button the `accordion` behaviour and the narrow screen form
// of `tabs` share (docs/design/display.md, sections 2 and 4). Not a
// behaviour: it enhances nothing by itself, and no page attaches it.
//
// It is a module of its own because a page attaches a behaviour by an address
// with a version (`accordion.js?v=…`) and an `import` writes none: imported by
// `tabs`, the accordion would be a second module, run twice, and the two would
// give out the same panel ids.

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
