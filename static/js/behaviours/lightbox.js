  // The neighbours' full files, ahead of the next move.
  for (const href of neighbours) decode(href);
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
// The sequence. A set or a link with `data-sequence="self"` (the default)
// steps through its own images. One with `data-sequence="page"` steps
// through every lightbox image on the page whose sequence is `page`, in
// document order, as one sequence that loops both ways, counted across the
// page ("5 of 55"). It is read at each opening, so rows a `load_more`
// appended join it. Links in a carousel's clones (`data-clone`) are left
// out: their twins on the real slides are in it once.
//
// The caption. The dialog shows the group label, then the caption, and
// with neither the image's alt text. The caption is the link's
// `data-caption`; the group label, when the set or link says
// `data-group-label="group"`, is the `data-lightbox-group` of the nearest
// element around the link that carries one: a gather group's section, a
// lens group, or the spread itself, each written by the kernel from the
// display plan, never read from headings on the page.
//
// Motion. A move is a crossfade of 240 ms, the incoming image drifting
// 32 px from the side it comes from (ease out, mirrored right to left);
// with `prefers-reduced-motion: reduce`, a 120 ms fade with no drift. The
// timings live in base.css. A new move starts from the frame on screen:
// the image covering most of it leaves from where it is, at the opacity
// the images on stage cover together, and the rest go, so presses never
// queue and the stage never flashes its background.
//
// Loading. The image box is the dialog's stage, a fixed size, the image
// fitted inside it; so the dialog first shows what the link already shows
// (the thumbnail, at the stage's size), then swaps in the full file in
// place once `img.decode()` says it is ready: no flash, no size change.
// The next and previous full files are fetched and decoded ahead; the
// last few decoded are kept ready, and any other load is stopped.
//
// The dialog follows the WAI ARIA modal dialog pattern: a native `dialog`
// opened with showModal() (the page behind is inert), labelled by the
// caption or "Image N of M", focus on the close button when it opens, Tab
// and Shift+Tab wrap inside it, Escape closes it, and focus returns to the
// link that opened it. Each move is announced (group label, caption,
// position) through one polite live region. Labels come translated from
// the data attributes of the set or link that opened it, else the English
// ones.

const DEFAULTS = {
  dialog: "Image {index} of {total}",
  position: "{index} of {total}",
  close: "Close",
  previous: "Previous image",
  next: "Next image",
};

// The drift, in CSS pixels; the durations are in base.css.
const DRIFT = 32;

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
const reducedMotion = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

// The set a gallery link belongs to; null for an image look's link.
const setOf = (link) => (link.hasAttribute("data-lightbox-item") ? link.closest("[data-lightbox-set]") : null);
// The element whose settings a link follows: its set, else itself.
const ownerOf = (link) => setOf(link) || link;
const sequenceOf = (link) => (ownerOf(link).dataset.sequence === "page" ? "page" : "self");

// A link in a carousel's clone is not a second image.
const live = (link) => !link.closest("[data-clone]");

// Every lightbox link on the page whose sequence is `page`, in document order.
function pageSequence() {
  return [...document.querySelectorAll('a[data-lightbox-item], a[data-behaviour="lightbox"]')].filter(
    (link) => live(link) && (link.hasAttribute("data-lightbox-item") ? setOf(link) !== null : true) && sequenceOf(link) === "page",
  );
}

// What the dialog shows for one link.
function describe(link) {
  const thumb = link.querySelector("img");
  const owner = ownerOf(link);
  let group = "";
  if (owner.dataset.groupLabel === "group") {
    const holder = link.closest("[data-lightbox-group]");
    group = holder ? holder.getAttribute("data-lightbox-group").trim() : "";
  }
  return {
    href: link.getAttribute("href"),
    thumb,
    alt: thumb ? thumb.alt : "",
    caption: (link.dataset.caption || "").trim(),
    group,
  };
}

// Full files decoded and kept, most recent last, and those on their way.
// A kept file is held by its loader, so the browser keeps it ready to
// draw; only the last few are kept, and a load nobody waits for any more
// (the image and its neighbours have moved on, or the dialog closed) is
// stopped, so a long run of fast moves leaves no trail of work behind it.
const KEEP = 6;
const decoded = new Map();
const pending = new Map();

function keep(href, loader) {
  decoded.delete(href);
  decoded.set(href, loader);
  while (decoded.size > KEEP) decoded.delete(decoded.keys().next().value);
}

// A kept loader that can still draw its file at once.
function ready(href) {
  const loader = decoded.get(href);
  if (!loader) return false;
  if (loader.complete && loader.naturalWidth > 0) return true;
  decoded.delete(href);
  return false;
}

function decode(href) {
  if (ready(href)) {
    keep(href, decoded.get(href));
    return Promise.resolve(true);
  }
  if (pending.has(href)) return pending.get(href).done;
  const loader = new Image();
  loader.decoding = "async";
  loader.src = href;
  // A browser may refuse to decode ahead a file it can still draw (a very
  // large bitmap, some SVG): then it is ready once it has loaded.
  const loaded = () =>
    loader.complete
      ? Promise.resolve(loader.naturalWidth > 0)
      : new Promise((resolve) => {
          loader.addEventListener("load", () => resolve(loader.naturalWidth > 0), { once: true });
          loader.addEventListener("error", () => resolve(false), { once: true });
        });
  const entry = { loader, stopped: false };
  entry.done = loader
    .decode()
    .then(() => true)
    .catch(loaded)
    .then((ok) => {
      const good = ok && !entry.stopped;
      if (good) keep(href, loader);
      return good;
    })
    .finally(() => {
      if (pending.get(href) === entry) pending.delete(href);
    });
  pending.set(href, entry);
  return entry.done;
}

// Stop every load but those of `wanted` (all of them when it is empty).
function settle(wanted) {
  for (const [href, entry] of pending) {
    if (wanted.has(href)) continue;
    entry.stopped = true;
    pending.delete(href);
    // An empty address ends the request; the decode then fails quietly.
    entry.loader.removeAttribute("src");
  }
}

// The address the dialog draws first: the full file when a kept loader
// can draw it at once, else what the link's own image already shows, else
// the full file (nothing better is loaded).
function firstSource(item) {
  if (ready(item.href)) return item.href;
  const thumb = item.thumb;
  if (thumb && thumb.complete && thumb.naturalWidth > 0 && thumb.currentSrc) return thumb.currentSrc;
  return item.href;
}

let dialog = null;
let parts = null;
// What is shown: the links, the index of the one shown, whether it loops,
// the labels, the link that opened it, and the image element on stage.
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
  const next = document.createElement("button");
  next.type = "button";
  next.className = "lightbox__button lightbox__next";
  nav.append(previous, counter, next);
  bar.append(nav, close);
  const figure = document.createElement("figure");
  figure.className = "lightbox__figure";
  const stage = document.createElement("div");
  stage.className = "lightbox__stage";
  const caption = document.createElement("figcaption");
  caption.className = "lightbox__caption";
  caption.id = "lightbox-caption";
  const group = document.createElement("span");
  group.className = "lightbox__group";
  const text = document.createElement("span");
  text.className = "lightbox__text";
  caption.append(group, text);
  figure.append(stage, caption);
  // One polite live region says each move: the group label, the caption
  // and the position, in that order.
  const status = document.createElement("p");
  status.className = "lightbox__status visually-hidden";
  status.setAttribute("aria-live", "polite");
  status.setAttribute("aria-atomic", "true");
  // The position is part of the dialog's description, so it is read when
  // the dialog opens; the live region says each move after that.
  dialog.setAttribute("aria-describedby", counter.id);
  dialog.append(bar, figure, status);
  document.body.append(dialog);
  parts = { close, previous, next, counter, stage, caption, group, text, nav, status };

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
  stage.addEventListener("pointerdown", (event) => {
    if (event.pointerType === "mouse") return;
    start = { x: event.clientX, y: event.clientY };
  });
  stage.addEventListener("pointerup", (event) => {
    if (!start) return;
    const dx = event.clientX - start.x;
    const dy = event.clientY - start.y;
    start = null;
    if (Math.abs(dx) < 40 || Math.abs(dx) < Math.abs(dy)) return;
    const forward = rtl(dialog) ? dx > 0 : dx < 0;
    step(forward ? 1 : -1);
  });
  stage.addEventListener("pointercancel", () => {
    start = null;
  });
  dialog.addEventListener("close", () => {
    const opener = shown && shown.opener;
    shown = null;
    parts.stage.replaceChildren();
    // Nothing is shown, so nothing is worth loading.
    settle(new Set());
    if (opener && opener.isConnected) opener.focus();
  });
}

function imageFor(item) {
  const image = document.createElement("img");
  image.className = "lightbox__image";
  image.alt = item.alt;
  image.decoding = "async";
  image.src = firstSource(item);
  return image;
}

// Put `image` on stage: at once when `by` is 0, else as a crossfade from
// the side the move comes from.
function place(image, by) {
  const stage = parts.stage;
  const current = shown.image;
  if (!current || by === 0) {
    stage.replaceChildren(image);
    shown.image = image;
    return;
  }
  const reduce = reducedMotion();
  const side = (rtl(dialog) ? -1 : 1) * Math.sign(by);
  // A move never waits for the one before it, and never drops the frame
  // on screen. When an earlier move is still running, the image that
  // covers most of the frame stays, held where it is drawn, at the opacity
  // all of them cover together, and leaves from there; the others go. The
  // stage never shows more than the leaving image and the arriving one,
  // and never shows its empty background where an image was.
  const onStage = [...stage.querySelectorAll(".lightbox__image")];
  let leaving = current;
  if (onStage.length > 1) {
    let clear = 1;
    let most = -1;
    for (const element of onStage) {
      const opacity = Number.parseFloat(getComputedStyle(element).opacity) || 0;
      clear *= 1 - opacity;
      if (opacity > most) {
        most = opacity;
        leaving = element;
      }
    }
    const transform = getComputedStyle(leaving).transform;
    leaving.style.transition = "none";
    leaving.style.opacity = String(1 - clear);
    leaving.style.transform = transform;
    for (const element of onStage) if (element !== leaving) element.remove();
  }
  image.dataset.entering = "";
  image.style.transition = "none";
  image.style.opacity = "0";
  image.style.transform = reduce ? "none" : `translateX(${DRIFT * side}px)`;
  stage.append(image);
  // Read the layout so the start states are drawn before the transitions.
  void image.getBoundingClientRect();
  image.style.transition = "";
  image.style.opacity = "1";
  image.style.transform = "none";
  // The image that was arriving or shown leaves from where it is now.
  delete leaving.dataset.entering;
  leaving.dataset.leaving = "";
  leaving.alt = "";
  leaving.style.transition = "";
  leaving.style.opacity = "0";
  leaving.style.transform = reduce ? "none" : `translateX(${-DRIFT * side}px)`;
  const gone = () => leaving.remove();
  leaving.addEventListener("transitionend", (event) => {
    if (event.propertyName === "opacity") gone();
  });
  // Without a transition (none drawn, a hidden tab) it still goes.
  setTimeout(gone, 600);
  image.addEventListener("transitionend", (event) => {
    if (event.propertyName === "opacity") delete image.dataset.entering;
  });
  shown.image = image;
}

function show(index, by) {
  const { links, loop, labels } = shown;
  const total = links.length;
  shown.index = loop ? (index + total) % total : Math.max(0, Math.min(total - 1, index));
  const item = describe(links[shown.index]);
  const image = imageFor(item);
  place(image, by);
  // Only this image's full file and its neighbours' are worth loading
  // now; any other load still running is stopped.
  const neighbours = [];
  if (total > 1) {
    for (const near of [shown.index + 1, shown.index - 1]) {
      const at = (near + total) % total;
      if (loop || at === near) neighbours.push(links[at].getAttribute("href"));
    }
  }
  settle(new Set([item.href, ...neighbours]));
  // The full file replaces what the link showed, in place, once decoded.
  if (image.getAttribute("src") !== item.href) {
    const wanted = shown;
    decode(item.href).then((ok) => {
      if (ok && shown === wanted && image.isConnected && !image.hasAttribute("data-leaving")) image.src = item.href;
    });
  }
  // The neighbours' full files, ahead of the next move.
  if (total > 1) {
    for (const near of [shown.index + 1, shown.index - 1]) {
      const at = (near + total) % total;
      if (loop || at === near) decode(links[at].getAttribute("href"));
    }
  }
  const caption = item.caption || (item.group ? "" : item.alt);
  parts.group.textContent = item.group;
  parts.group.hidden = !item.group;
  parts.text.textContent = caption;
  parts.text.hidden = !caption;
  const named = Boolean(item.group || caption);
  parts.caption.hidden = !named;
  const position = { index: shown.index + 1, total };
  const where = fill(labels.position, position);
  parts.counter.textContent = where;
  parts.nav.hidden = total < 2;
  parts.previous.disabled = !loop && shown.index === 0;
  parts.next.disabled = !loop && shown.index === total - 1;
  parts.status.textContent = [item.group, caption, total > 1 ? where : ""].filter(Boolean).join(". ");
  // Named by the caption, else by "Image N of M".
  if (named) {
    dialog.removeAttribute("aria-label");
    dialog.setAttribute("aria-labelledby", parts.caption.id);
  } else {
    dialog.removeAttribute("aria-labelledby");
    dialog.setAttribute("aria-label", fill(labels.dialog, position));
  }
}

function step(by) {
  // One image: nothing to move to, whatever `loop` says.
  if (!shown || shown.links.length < 2) return false;
  const before = shown.index;
  const total = shown.links.length;
  const target = shown.index + by;
  if (!shown.loop && (target < 0 || target >= total)) return false;
  show(target, by);
  // A disabled button never keeps focus: it moves to the other one.
  if (document.activeElement && document.activeElement.disabled) {
    (by > 0 ? parts.previous : parts.next).focus();
  }
  return before !== shown.index;
}

function open(links, index, loop, labels, opener) {
  if (!dialog) build();
  shown = { links, index, loop, labels, opener, image: null };
  parts.close.setAttribute("aria-label", labels.close);
  parts.previous.setAttribute("aria-label", labels.previous);
  parts.next.setAttribute("aria-label", labels.next);
  parts.previous.textContent = rtl(document.documentElement) ? "›" : "‹";
  parts.next.textContent = rtl(document.documentElement) ? "‹" : "›";
  show(index, 0);
  dialog.showModal();
  parts.close.focus();
}

const plainClick = (event) => !(event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey);

// The page's first set, whose labels an image look's link without labels
// of its own borrows.
const firstSet = document.querySelector('[data-behaviour="lightbox"][data-lightbox-set]');

// Open `link`: in the page's sequence, or in its own set, or alone.
function openFrom(link, set) {
  const owner = set || link;
  const labels = labelsOf(owner.hasAttribute("data-label-close") ? owner : set || firstSet);
  if (sequenceOf(link) === "page") {
    const links = pageSequence();
    const at = links.indexOf(link);
    if (at >= 0) {
      open(links, at, true, labels, link);
      return;
    }
  }
  if (set) {
    // Read at each click, so rows `load_more` appended join the set.
    const links = [...set.querySelectorAll("a[data-lightbox-item]")].filter(live);
    open(links, Math.max(0, links.indexOf(link)), set.dataset.loop !== "false", labels, link);
  } else {
    open([link], 0, false, labels, link);
  }
}

for (const set of document.querySelectorAll('[data-behaviour="lightbox"][data-lightbox-set]')) {
  set.addEventListener("click", (event) => {
    const link = event.target.closest("a[data-lightbox-item]");
    if (!link || !set.contains(link) || !plainClick(event)) return;
    event.preventDefault();
    openFrom(link, set);
  });
}

// An image look's link, delegated from the document, so links rows a
// `load_more` appended open the dialog too.
document.addEventListener("click", (event) => {
  const link = event.target instanceof Element ? event.target.closest('a[data-behaviour="lightbox"]') : null;
  if (!link || !plainClick(event)) return;
  event.preventDefault();
  openFrom(link, null);
});
