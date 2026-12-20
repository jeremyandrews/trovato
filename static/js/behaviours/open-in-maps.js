// Kernel behaviour `open_in_maps` (docs/design/display.md, section 2): a
// place's maps menu, `details[data-behaviour="open_in_maps"]` holding a
// `summary` (the disclosure button) and a list of plain links. Without this
// module the `details` opens and closes it and the links navigate.
//
// What the module adds, following the WAI ARIA disclosure pattern:
// - Down (or Up) on the button opens the menu and moves focus to its first
//   (or last) link; Down, Up, Home and End move between the links;
// - Escape closes the menu and puts focus back on its button;
// - a click outside an open menu closes it, and opening one closes the
//   others;
// - leaving the page (`pagehide`) closes every menu, so one restored from
//   the back and forward cache is closed.
//
// Taps must navigate everywhere, a map pin's popup included. So the links
// are plain anchors, and nothing here calls `preventDefault` or
// `stopPropagation` on a link's activation; the outside click handler
// listens for `click` (never `pointerdown` or `touchstart`, which arrive
// before a link inside the menu is activated) and ignores every event whose
// target is inside a menu. Everything is delegated from the document, so a
// menu a map plugin draws later (in a pin's popup) works the same.

const MENU = 'details[data-behaviour="open_in_maps"]';

const links = (menu) => [...menu.querySelectorAll(".look-maps__links a[href]")];
const openMenus = () => [...document.querySelectorAll(`${MENU}[open]`)];

function close(menu, focusButton) {
  if (!menu.open) return;
  menu.open = false;
  if (focusButton) menu.querySelector("summary")?.focus();
}

// Opening one menu closes the others. `toggle` does not bubble: caught on
// the way down.
document.addEventListener(
  "toggle",
  (event) => {
    const menu = event.target;
    if (!(menu instanceof HTMLDetailsElement) || !menu.matches(MENU) || !menu.open) return;
    for (const other of openMenus()) if (other !== menu) close(other, false);
  },
  true,
);

// A click anywhere outside every open menu closes them. A click inside a
// menu (its button, its links) is left alone, so a link is always
// activated before anything closes.
document.addEventListener("click", (event) => {
  const target = event.target instanceof Element ? event.target : null;
  if (target && target.closest(MENU)) return;
  for (const menu of openMenus()) close(menu, false);
});

document.addEventListener("keydown", (event) => {
  const target = event.target instanceof Element ? event.target : null;
  const menu = target && target.closest(MENU);
  if (!menu) return;
  const items = links(menu);
  const onButton = target.matches("summary");
  const at = items.indexOf(target);
  if (event.key === "Escape" && menu.open) {
    event.preventDefault();
    close(menu, true);
    return;
  }
  if (!items.length) return;
  let next = null;
  if (onButton && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
    menu.open = true;
    next = event.key === "ArrowDown" ? items[0] : items[items.length - 1];
  } else if (at >= 0) {
    if (event.key === "ArrowDown") next = items[(at + 1) % items.length];
    else if (event.key === "ArrowUp") next = items[(at - 1 + items.length) % items.length];
    else if (event.key === "Home") next = items[0];
    else if (event.key === "End") next = items[items.length - 1];
  }
  if (next) {
    event.preventDefault();
    next.focus();
  }
});

// Focus leaving an open menu by Tab closes it, as a click outside would.
document.addEventListener("focusout", (event) => {
  const menu = event.target instanceof Element ? event.target.closest(MENU) : null;
  if (!menu || !menu.open) return;
  const to = event.relatedTarget;
  if (to instanceof Element && menu.contains(to)) return;
  // A tap on a link inside the menu may blur first in some browsers; only
  // close when focus has gone somewhere else on the page.
  if (to instanceof Element) close(menu, false);
});

window.addEventListener("pagehide", () => {
  for (const menu of openMenus()) close(menu, false);
});
