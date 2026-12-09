// Kernel behaviour `lightbox` (docs/design/display.md, sections 2 and 4):
// an image link opens its image in a modal dialog. Without this module the
// link opens the image itself.
//
// Two kinds of markup are enhanced:
// - an image look's link, `a[data-behaviour="lightbox"]`: one image;
// - the gallery spread, `[data-behaviour="lightbox"][data-lightbox-set]`
//   holding `a[data-lightbox-item]` links: the images of the set, with
//   previous and next by buttons, Left and Right and a swipe, looping when
//   `data-loop` is "true", a caption from `data-caption`, and a counter.
//
// The dialog follows the WAI ARIA modal dialog pattern: a native `dialog`
// opened with showModal() (the page behind is inert), labelled by the
// caption or "Image N of M", focus on the close button when it opens, Tab
// and Shift+Tab wrap inside it, Escape closes it, and focus returns to the
// link that opened it. Labels come translated from the set's data
// attributes; an image look's link uses the set's labels when the page has
// a gallery, else the English ones.

const DEFAULTS = {
  dialog: "Image {index} of {total}",
  position: "{index} of {total}",
  close: "Close",
  previous: "Previous image",
  next: "Next image",
};

const fill = (pattern, values) => pattern.replace(/\{(\w+)\}/g, (all, key) => (key in values ? String(values[key]) : all));

const labelsOf = (box) => {
  const labels = { ...DEFAULTS };
  if (!box) return labels;
  for (const key of Object.keys(DEFAULTS)) {
    const value = box.getAttribute(`data-label-${key}`);
    if (value) labels[key] = value;
  }
  return labels;
};

const rtl = (element) => getComputedStyle(element).direction === "rtl";

let dialog = null;
let parts = null;
// What is shown: the links of the set, the index of the one shown, whether
// it loops, the labels, and the link that opened it.
let shown = null;

function build() {
  dialog = document.createElement("dialog");
  dialog.className = "lightbox";
  const bar = document.createElement("div");
  bar.className = "lightbox__bar";
  const close = document.createElement("button");
  close.type = "button";
  close.className = "lightbox__close";
  close.textContent = "×";
  const nav = document.createElement("div");
  nav.className = "lightbox__nav";
  const previous = document.createElement("button");
  previous.type = "button";
  previous.className = "lightbox__button lightbox__previous";
  const counter = document.createElement("p");
  counter.className = "lightbox__counter";
  counter.id = "lightbox-counter";
  counter.setAttribute("aria-live", "polite");
  const next = document.createElement("button");
  next.type = "button";
  next.className = "lightbox__button lightbox__next";
  nav.append(previous, counter, next);
  bar.append(nav, close);
  const figure = document.createElement("figure");
  figure.className = "lightbox__figure";
  const image = document.createElement("img");
  image.className = "lightbox__image";
  const caption = document.createElement("figcaption");
  caption.className = "lightbox__caption";
  caption.id = "lightbox-caption";
  figure.append(image, caption);
  dialog.append(bar, figure);
  document.body.append(dialog);
  parts = { close, previous, next, counter, image, caption, nav };

  close.addEventListener("click", () => dialog.close());
  previous.addEventListener("click", () => step(-1));
  next.addEventListener("click", () => step(1));
  // A click on the backdrop (the dialog element itself) closes it.
  dialog.addEventListener("click", (event) => {
    if (event.target === dialog) dialog.close();
  });
  dialog.addEventListener("keydown", (event) => {
    if (event.key === "Tab") {
      // Focus stays inside the dialog: Tab from the last control goes to
      // the first, Shift+Tab from the first to the last.
      const focusable = [...dialog.querySelectorAll("button")].filter((b) => !b.disabled && !b.hidden && b.offsetParent !== null);
      if (!focusable.length) return;
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
      return;
    }
    if (!shown || shown.links.length < 2) return;
    const forward = rtl(dialog) ? "ArrowLeft" : "ArrowRight";
    const back = rtl(dialog) ? "ArrowRight" : "ArrowLeft";
    if (event.key === forward) {
      event.preventDefault();
      step(1);
    } else if (event.key === back) {
      event.preventDefault();
      step(-1);
    }
  });
  // A horizontal swipe on the image moves to the next or previous image.
  let start = null;
  image.addEventListener("pointerdown", (event) => {
    if (event.pointerType === "mouse") return;
    start = { x: event.clientX, y: event.clientY };
  });
  image.addEventListener("pointerup", (event) => {
    if (!start) return;
    const dx = event.clientX - start.x;
    const dy = event.clientY - start.y;
    start = null;
    if (Math.abs(dx) < 40 || Math.abs(dx) < Math.abs(dy)) return;
    const forward = rtl(dialog) ? dx > 0 : dx < 0;
    step(forward ? 1 : -1);
  });
  image.addEventListener("pointercancel", () => {
    start = null;
  });
  dialog.addEventListener("close", () => {
    const opener = shown && shown.opener;
    shown = null;
    parts.image.removeAttribute("src");
    if (opener && opener.isConnected) opener.focus();
  });
}

function show(index) {
  const { links, loop, labels } = shown;
  const total = links.length;
  shown.index = loop ? (index + total) % total : Math.max(0, Math.min(total - 1, index));
  const link = links[shown.index];
  const img = link.querySelector("img");
  parts.image.src = link.getAttribute("href");
  parts.image.alt = img ? img.alt : "";
  const caption = link.dataset.caption || "";
  parts.caption.textContent = caption;
  parts.caption.hidden = !caption;
  const position = { index: shown.index + 1, total };
  parts.counter.textContent = fill(labels.position, position);
  parts.nav.hidden = total < 2;
  parts.previous.disabled = !loop && shown.index === 0;
  parts.next.disabled = !loop && shown.index === total - 1;
  // Named by the caption, else by "Image N of M".
  if (caption) {
    dialog.removeAttribute("aria-label");
    dialog.setAttribute("aria-labelledby", parts.caption.id);
  } else {
    dialog.removeAttribute("aria-labelledby");
    dialog.setAttribute("aria-label", fill(labels.dialog, position));
  }
}

function step(by) {
  if (!shown) return;
  const before = shown.index;
  show(shown.index + by);
  // A disabled button never keeps focus: it moves to the other one.
  if (document.activeElement && document.activeElement.disabled) {
    (by > 0 ? parts.previous : parts.next).focus();
  }
  return before !== shown.index;
}

function open(links, index, loop, labels, opener) {
  if (!dialog) build();
  shown = { links, index, loop, labels, opener };
  parts.close.setAttribute("aria-label", labels.close);
  parts.previous.setAttribute("aria-label", labels.previous);
  parts.next.setAttribute("aria-label", labels.next);
  parts.previous.textContent = rtl(document.documentElement) ? "›" : "‹";
  parts.next.textContent = rtl(document.documentElement) ? "‹" : "›";
  show(index);
  dialog.showModal();
  parts.close.focus();
}

const plainClick = (event) => !(event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey);

const firstSet = document.querySelector('[data-behaviour="lightbox"][data-lightbox-set]');

for (const set of document.querySelectorAll('[data-behaviour="lightbox"][data-lightbox-set]')) {
  const labels = labelsOf(set);
  const loop = set.dataset.loop !== "false";
  set.addEventListener("click", (event) => {
    const link = event.target.closest("a[data-lightbox-item]");
    if (!link || !set.contains(link) || !plainClick(event)) return;
    // Read at each click, so rows `load_more` appended join the set.
    const links = [...set.querySelectorAll("a[data-lightbox-item]")];
    event.preventDefault();
    open(links, links.indexOf(link), loop, labels, link);
  });
}

for (const link of document.querySelectorAll('a[data-behaviour="lightbox"]')) {
  link.addEventListener("click", (event) => {
    if (!plainClick(event)) return;
    event.preventDefault();
    open([link], 0, false, labelsOf(firstSet), link);
  });
}
