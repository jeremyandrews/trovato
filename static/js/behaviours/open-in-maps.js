// Kernel behaviour `open_in_maps` (docs/design/display.md, section 2): a
// place's maps menu, `details[data-behaviour="open_in_maps"]` holding a
// `summary` (the disclosure button) and a list of plain links. Without this
// module the `details` opens and closes it and the links navigate.
//
// What the module adds, following the WAI ARIA disclosure pattern:
// - Down (or Up) on the button opens the menu and moves focus to its first
//   (or last) link; Down, Up, Home and End move between the links;
// - Escape closes an open menu, wherever focus is (a menu opened with the
//   pointer in Safari leaves focus on the page), and puts focus back on its
//   button when focus was inside it;
// - a click outside an open menu closes it, and opening one closes the
//   others; focus leaving it by the keyboard closes it;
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

// Opening one menu closes the others. The `open` attribute is watched, not
// `toggle`: that event is a task of its own, so a menu's can arrive after
// the next menu was opened, and would close the newer one. The observer has
// every opening in order before the page does anything else, and the last
// one stays.
new MutationObserver((changes) => {
  const opened = changes.map((change) => change.target).filter((menu) => menu.matches(MENU) && menu.open);
  if (!opened.length) return;
  const last = opened[opened.length - 1];
  for (const other of openMenus()) if (other !== last) close(other, false);
}).observe(document, { attributeFilter: ["open"], subtree: true });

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
  if (event.key === "Escape") {
    const open = openMenus();
    if (!open.length) return;
    event.preventDefault();
    for (const each of open) close(each, each === menu);
    return;
  }
  if (!menu) return;
  const items = links(menu);
  const onButton = target.matches("summary");
  const at = items.indexOf(target);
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

// Focus leaving an open menu by the keyboard (Tab) closes it, as a click
// outside would. Never while a pointer is pressed: a press inside the menu
// on something that takes no focus (a link in Safari, the menu's padding)
// moves focus to a focusable ancestor outside it, such as a map, and
// closing then would lose the link before its click. The press is only
// noted, never acted on.
let pressed = false;
document.addEventListener("pointerdown", () => {
  pressed = true;
}, { capture: true, passive: true });
for (const type of ["pointerup", "pointercancel"]) {
  document.addEventListener(type, () => {
    setTimeout(() => {
      pressed = false;
    }, 0);
  }, { capture: true, passive: true });
}
document.addEventListener("focusout", (event) => {
  if (pressed) return;
  const menu = event.target instanceof Element ? event.target.closest(MENU) : null;
  if (!menu || !menu.open) return;
  const to = event.relatedTarget;
  if (to instanceof Element && menu.contains(to)) return;
  if (to instanceof Element) close(menu, false);
});

window.addEventListener("pagehide", () => {
  for (const menu of openMenus()) close(menu, false);
});
