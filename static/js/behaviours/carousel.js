// Kernel behaviour `carousel` (docs/design/display.md, sections 2 and 4):
// a row of slides that scrolls sideways gains the WAI ARIA carousel
// pattern. Without this module it is a scroll snap row a visitor scrolls,
// swipes or moves with the keys of its focused track.
//
// Two kinds of markup are enhanced:
// - the carousel spread, [data-behaviour="carousel"][data-spread] holding
//   a `.spread-carousel__track` of `.spread-carousel__slide`s, its settings
//   and translated labels in data attributes;
// - an `image_carousel` look, [data-behaviour="carousel"] holding a
//   `.look-carousel__slides` list: loop from `data-loop`, one slide a move.
//
// What it adds: `aria-roledescription="carousel"`; previous and next
// buttons; a count ("3 of 12", "Slides 4 to 6 of 12" with several in view)
// and a polite live region naming the slide, off while the slides rotate
// by themselves; dots, which make it the tabbed carousel (dots are tabs,
// slides tab panels); Left and Right on the focused carousel (reversed on
// right to left pages); autoplay, stopped while the pointer is over the
// carousel, stopped for good once focus has come in, and by its rotation
// button, which is the first control; a fade instead of a slide.
//
// The loop: `aria-hidden` clones of the last slides go before the first
// and of the first slides after the last, as many as can be in view at
// once. A clone's links and buttons are out of the tab order (keyboard
// users reach the same content on its real slide), and a click on one acts
// on its twin in the real slide, so a clone in view is as usable by pointer
// as the slide it copies. Buttons, keys and swipes move onto a clone like onto any slide;
// when the row comes to rest (`scrollend`) on a clone, it is moved without
// animation to the same place among the real slides. So every move wraps
// both ways, and the count and the live region always name the real
// slide. Asking for reduced motion makes every move instant and stops
// autoplay from starting.

const DEFAULTS = {
  carousel: "carousel",
  slide: "slide",
  previous: "Previous slide",
  next: "Next slide",
  stop: "Stop slide rotation",
  start: "Start slide rotation",
  slides: "Slides",
  position: "{index} of {total}",
  status: "Slide {index} of {total}",
  "status-range": "Slides {from} to {to} of {total}",
  dot: "Slide {index}",
};

const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
const hasScrollEnd = "onscrollend" in window;

const fill = (pattern, values) => pattern.replace(/\{(\w+)\}/g, (all, key) => (key in values ? String(values[key]) : all));

function labelsOf(root) {
  const labels = { ...DEFAULTS };
  for (const key of Object.keys(DEFAULTS)) {
    const value = root.getAttribute(`data-label-${key}`);
    if (value) labels[key] = value;
  }
  return labels;
}

function button(className, text, label) {
  const b = document.createElement("button");
  b.type = "button";
  b.className = className;
  b.textContent = text;
  if (label) b.setAttribute("aria-label", label);
  return b;
}

// What can take focus inside a slide.
const FOCUSABLE = "a[href], button, input, select, textarea, summary, iframe, [tabindex], [contenteditable]";

// Each clone's real slide, for a click on the clone.
const twinOf = new WeakMap();

/** A copy of `slide` for the loop: never focused, never read, clicked
 * through to the real slide. */
function cloneOf(slide) {
  const copy = slide.cloneNode(true);
  copy.removeAttribute("id");
  for (const el of copy.querySelectorAll("[id]")) el.removeAttribute("id");
  copy.setAttribute("aria-hidden", "true");
  for (const el of copy.querySelectorAll(FOCUSABLE)) el.tabIndex = -1;
  copy.dataset.clone = "true";
  twinOf.set(copy, slide);
  return copy;
}

/** A click on a control in a clone: the same control on the real slide is
 * clicked instead, so any behaviour bound to it (a lightbox, say) runs. A
 * click with a modifier key is left to the browser (the clone's link has
 * the same address). */
function clickThrough(event) {
  if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
  const clone = event.target.closest("[data-clone]");
  const twin = clone && twinOf.get(clone);
  if (!twin) return;
  const control = event.target.closest("a, button, summary, label, input, select, textarea");
  if (!control || !clone.contains(control)) return;
  const place = [...clone.querySelectorAll("*")].indexOf(control);
  const real = twin.querySelectorAll("*")[place];
  if (!real) return;
  event.preventDefault();
  real.click();
}

let carousels = 0;

function enhance(root, track, spread) {
  const real = [...track.children];
  const n = real.length;
  if (n < 2 || root.dataset.enhanced) return;
  root.dataset.enhanced = "true";
  const id = `carousel-${carousels++}`;
  const labels = labelsOf(root);
  const data = root.dataset;
  const fade = spread && data.effect === "fade";
  const loop = data.loop === "true";
  const dots = spread && data.dots === "true";
  // A fade has no row to scroll, so without dots its arrows are the only
  // way a mouse moves it: they are drawn whatever the setting says.
  const arrows = !spread || data.arrows !== "false" || (fade && !dots);
  const count = !spread || data.count !== "false";
  const perMove = Math.max(1, Number(data.perMove) || 1);
  const perViewMax = fade ? 1 : Math.max(1, Number(data.perViewMax) || 1);
  const autoplay = spread && data.autoplay === "true";
  const interval = Math.max(2000, Number(data.interval) || 5000);
  const prefix = spread ? "spread-carousel" : "look-carousel";
  const rtl = () => getComputedStyle(root).direction === "rtl";

  root.setAttribute("aria-roledescription", labels.carousel);
  real.forEach((slide, i) => {
    if (!slide.id) slide.id = `${id}-slide-${i + 1}`;
    slide.setAttribute("aria-roledescription", labels.slide);
    slide.setAttribute("aria-label", fill(labels.position, { index: i + 1, total: n }));
    // A look's slides are list items and stay so.
    if (spread) slide.setAttribute("role", "group");
  });

  // The loop's clones: as many of the last slides before the first, and
  // of the first after the last, as can be in view or moved past at once.
  // A move forward from the last real start shows `perMove` slides past
  // the end and leaves `perView` in view, one fewer than the two summed;
  // the peek of the next slide needs one more.
  const peek = root.classList.contains(`${prefix}--peek`);
  const k = loop && !fade ? Math.min(n, perViewMax + perMove - 1 + (peek ? 1 : 0)) : 0;
  if (k) {
    track.prepend(...real.slice(n - k).map(cloneOf));
    track.append(...real.slice(0, k).map(cloneOf));
    track.addEventListener("click", clickThrough);
  }
  const all = () => [...track.children];
  const realOf = (slot) => ((((slot - k) % n) + n) % n);

  // The controls: the rotation button first, then previous, count, next.
  const controls = document.createElement("div");
  controls.className = `${prefix}__controls`;
  let rotation = null;
  if (autoplay) {
    rotation = button(`${prefix}__button ${prefix}__rotation`, "");
    controls.append(rotation);
  }
  const previous = arrows ? button(`${prefix}__button ${prefix}__previous`, "", labels.previous) : null;
  const following = arrows ? button(`${prefix}__button ${prefix}__next`, "", labels.next) : null;
  const shown = count ? document.createElement("span") : null;
  if (shown) {
    shown.className = `${prefix}__count`;
    shown.setAttribute("aria-hidden", "true");
  }
  for (const part of [previous, shown, following]) if (part) controls.append(part);
  const status = document.createElement("div");
  status.className = "visually-hidden";
  status.setAttribute("aria-live", "polite");
  status.setAttribute("aria-atomic", "true");
  track.before(controls);
  track.after(status);
  const arrowText = () => {
    if (previous) previous.textContent = rtl() ? "›" : "‹";
    if (following) following.textContent = rtl() ? "‹" : "›";
  };
  arrowText();

  let dotList = null;
  let dotButtons = [];
  if (dots) {
    dotList = document.createElement("div");
    dotList.className = `${prefix}__dots`;
    dotList.setAttribute("role", "tablist");
    dotList.setAttribute("aria-label", labels.slides);
    dotButtons = real.map((slide, i) => {
      const dot = button(`${prefix}__dot`, "", fill(labels.dot, { index: i + 1 }));
      dot.setAttribute("role", "tab");
      dot.id = `${id}-dot-${i + 1}`;
      dot.setAttribute("aria-controls", slide.id);
      slide.setAttribute("role", "tabpanel");
      dotList.append(dot);
      return dot;
    });
    status.before(dotList);
  }

  // Where the row is: the real index of the first slide in view, and the
  // slot (a child of the track, clones counted) a move is heading for.
  let index = 0;
  let heading = null;

  const gap = () => parseFloat(getComputedStyle(track).columnGap) || 0;
  const perView = () => {
    if (fade) return 1;
    const width = real[0].getBoundingClientRect().width;
    if (!width) return 1;
    // Whole slides in view: a peek shows part of one more, which is not
    // counted; the small margin absorbs rounding in the layout.
    return Math.max(1, Math.floor((track.clientWidth + gap()) / (width + gap()) + 0.05));
  };
  // How far `slot` is from the start of the track, in pixels along the
  // reading direction.
  const offset = (slot, slides = all()) => {
    const box = track.getBoundingClientRect();
    const r = slides[slot].getBoundingClientRect();
    return rtl() ? box.right - r.right : r.left - box.left;
  };
  const nearest = () => {
    let best = 0;
    let distance = Infinity;
    const slides = all();
    slides.forEach((_, slot) => {
      const d = Math.abs(offset(slot, slides));
      if (d < distance) {
        distance = d;
        best = slot;
      }
    });
    return best;
  };
  const instant = () => reducedMotion.matches;
  const align = (slot, animate) => {
    const d = offset(slot);
    // An absolute scroll: `scroll-snap-stop: always` stops a relative one
    // (scrollBy) at the next slide.
    track.scrollTo({
      left: track.scrollLeft + (rtl() ? -d : d),
      behavior: animate && !instant() ? "smooth" : "instant",
    });
  };
  const lastStart = () => Math.max(0, n - perView());

  const update = () => {
    const many = Math.min(perView(), n);
    const total = n;
    const from = index + 1;
    const to = loop ? ((index + many - 1) % n) + 1 : Math.min(n, index + many);
    const text = many > 1
      ? fill(labels["status-range"], { from, to, total })
      : fill(labels.status, { index: from, total });
    if (shown) shown.textContent = many > 1 ? fill(labels["status-range"], { from, to, total }) : fill(labels.position, { index: from, total });
    status.textContent = text;
    if (previous) previous.disabled = !loop && index <= 0;
    if (following) following.disabled = !loop && index >= lastStart();
    const last = lastStart();
    dotButtons.forEach((dot, i) => {
      // Without the loop the row stops when its last slide is in view:
      // a dot for a later start would select a slide it cannot reach.
      dot.hidden = !loop && !fade && i > last;
      const on = i === index;
      dot.setAttribute("aria-selected", String(on));
      dot.tabIndex = on ? 0 : -1;
    });
    if (fade) {
      real.forEach((slide, i) => {
        if (i === index) slide.dataset.current = "true";
        else delete slide.dataset.current;
      });
    }
    // A disabled button never keeps focus.
    if (document.activeElement && document.activeElement.disabled) {
      (document.activeElement === previous ? following : previous)?.focus();
    }
  };

  // Every slide fits: nothing moves, no control is needed, no clone shows.
  const still = () => !fade && n <= perView();
  const layout = () => {
    const isStill = still();
    root.toggleAttribute("data-still", isStill);
    for (const clone of track.querySelectorAll(":scope > [data-clone]")) clone.hidden = isStill;
    // Hiding the focused control would drop the focus: give it to the track.
    if (isStill && controls.contains(document.activeElement)) track.focus();
    controls.hidden = isStill;
    if (dotList) dotList.hidden = isStill;
    if (isStill) index = 0;
    else if (!fade) align(k + index, false);
    update();
  };

  // The row came to rest: from a clone, move without animation to the same
  // place among the real slides, and name the slide now first in view.
  const settle = () => {
    if (fade || still()) return;
    // A move of ours still on its way: this is the end of an earlier
    // scroll (the instant re-centre's own `scrollend` can arrive after the
    // next move has begun), not the rest the move is heading for.
    // A row at either end of its scroll has gone as far as it can.
    const scrolled = Math.abs(track.scrollLeft);
    const atLimit = scrolled < 2 || scrolled > track.scrollWidth - track.clientWidth - 2;
    if (heading !== null && !atLimit && heading < all().length && Math.abs(offset(heading)) > 2) return;
    heading = null;
    let slot = nearest();
    if (k) {
      const canonical = k + realOf(slot);
      if (canonical !== slot) {
        align(canonical, false);
        slot = canonical;
      }
    }
    index = k ? realOf(slot) : Math.min(slot, lastStart());
    update();
  };
  // The visitor's own scroll takes over from a move of ours.
  for (const type of ["pointerdown", "touchstart", "wheel"]) {
    track.addEventListener(type, () => {
      heading = null;
    }, { passive: true });
  }
  if (hasScrollEnd) {
    track.addEventListener("scrollend", settle);
  } else {
    let timer = 0;
    track.addEventListener("scroll", () => {
      clearTimeout(timer);
      timer = setTimeout(settle, 150);
    });
  }

  // Move by `by` slides (negative is back), wrapping with the loop.
  const go = (by) => {
    if (still()) return;
    // Never more than the slides out of view: two slides moved by four
    // still move by one.
    by = Math.sign(by) * Math.min(Math.abs(by), Math.max(1, n - perView()));
    if (fade) {
      index = loop ? (((index + by) % n) + n) % n : Math.max(0, Math.min(n - 1, index + by));
      update();
      return;
    }
    if (k) {
      // A whole turn is no move; a move of more slides than there are is
      // the rest of a turn, never more than the clones reach.
      by %= n;
      if (by === 0) return;
      let from = heading ?? nearest();
      const canonical = k + realOf(from);
      if (canonical !== from) {
        // Start from the real slides, so the move never runs past the
        // clones; the content there is the same, so nothing jumps.
        align(canonical, false);
        from = canonical;
      }
      heading = from + by;
      index = realOf(heading);
      align(heading, true);
    } else {
      const to = Math.max(0, Math.min(lastStart(), index + by));
      heading = to;
      index = to;
      align(to, true);
    }
    update();
  };
  const goTo = (target) => {
    if (fade) {
      index = target;
      update();
      return;
    }
    const to = k ? k + target : Math.min(target, lastStart());
    heading = to;
    index = k ? target : to;
    align(to, true);
    update();
  };

  if (previous) previous.addEventListener("click", () => go(-perMove));
  if (following) following.addEventListener("click", () => go(perMove));
  dotButtons.forEach((dot, i) => {
    dot.addEventListener("click", () => goTo(i));
    dot.addEventListener("keydown", (event) => {
      const back = rtl() ? "ArrowRight" : "ArrowLeft";
      const forward = rtl() ? "ArrowLeft" : "ArrowRight";
      // The dots there are: every slide, or without the loop each start
      // the row can rest on.
      const m = loop || fade ? n : lastStart() + 1;
      let to;
      if (event.key === forward) to = (i + 1) % m;
      else if (event.key === back) to = (i - 1 + m) % m;
      else if (event.key === "Home") to = 0;
      else if (event.key === "End") to = m - 1;
      else return;
      event.preventDefault();
      event.stopPropagation();
      goTo(to);
      dotButtons[to].focus();
    });
  });

  // Left and Right on the track or a control. Never on a link or button
  // inside a slide: the move would take its slide, and the focus with it,
  // out of view, and so would the browser's own sideways scroll of the
  // track, which is held back too. A form field keeps its arrows.
  root.addEventListener("keydown", (event) => {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (event.target.closest("input, textarea, select, [contenteditable]")) return;
    const back = rtl() ? "ArrowRight" : "ArrowLeft";
    const forward = rtl() ? "ArrowLeft" : "ArrowRight";
    if (event.key !== back && event.key !== forward) return;
    event.preventDefault();
    if (event.target !== track && !controls.contains(event.target)) return;
    go(event.key === forward ? perMove : -perMove);
  });

  // A fade has no row to scroll: a sideways swipe moves it.
  if (fade) {
    let start = null;
    track.addEventListener("pointerdown", (event) => {
      if (event.pointerType !== "mouse") start = { x: event.clientX, y: event.clientY };
    });
    track.addEventListener("pointerup", (event) => {
      if (!start) return;
      const dx = event.clientX - start.x;
      const dy = event.clientY - start.y;
      start = null;
      if (Math.abs(dx) < 40 || Math.abs(dx) < Math.abs(dy)) return;
      go((rtl() ? dx > 0 : dx < 0) ? perMove : -perMove);
    });
    track.addEventListener("pointercancel", () => {
      start = null;
    });
  }

  // Autoplay. `playing` is the visitor's choice (the rotation button), off
  // from the start when they ask for reduced motion, and off once focus
  // has come into the carousel, until they press the button. The pointer
  // over the carousel holds the rotation while there.
  let playing = autoplay && !reducedMotion.matches;
  let hovered = false;
  let timer = 0;
  const rotate = () => {
    clearInterval(timer);
    const running = playing && !hovered && !still();
    // The live region is quiet while the slides move by themselves.
    status.setAttribute("aria-live", running ? "off" : "polite");
    track.setAttribute("aria-live", running ? "off" : "polite");
    if (rotation) {
      rotation.setAttribute("aria-label", playing ? labels.stop : labels.start);
      rotation.textContent = playing ? "❚❚" : "▶";
    }
    // Without the loop, rotation that reaches the end starts again from
    // the first slide rather than stand still while it says it rotates.
    const atEnd = () => !loop && index >= (fade ? n - 1 : lastStart());
    if (running) timer = setInterval(() => (atEnd() ? goTo(0) : go(perMove)), interval);
  };
  // A press on the rotation button focuses it before its click: that
  // focus is the press, not focus arriving, and the click decides.
  let pressing = false;
  if (rotation) {
    rotation.addEventListener("pointerdown", () => {
      pressing = true;
    });
    rotation.addEventListener("click", () => {
      playing = !playing;
      pressing = false;
      rotate();
    });
  }
  root.addEventListener("pointerenter", () => {
    hovered = true;
    rotate();
  });
  root.addEventListener("pointerleave", () => {
    hovered = false;
    rotate();
  });
  // Focus arriving anywhere in the carousel, the rotation button too,
  // stops the rotation until the button is pressed.
  root.addEventListener("focusin", (event) => {
    if (!(event.target === rotation && pressing)) playing = false;
    rotate();
  });
  root.addEventListener("focusout", (event) => {
    pressing = false;
    if (event.relatedTarget && root.contains(event.relatedTarget)) return;
    rotate();
  });
  reducedMotion.addEventListener("change", () => {
    if (reducedMotion.matches && playing) {
      playing = false;
      rotate();
    }
  });

  // A new width may change how many slides are in view: stay on the same
  // slide.
  let width = track.clientWidth;
  new ResizeObserver(() => {
    if (track.clientWidth === width) return;
    width = track.clientWidth;
    heading = null;
    arrowText();
    layout();
    // Still or not may have changed: rotation starts or stops with it.
    rotate();
  }).observe(track);

  layout();
  rotate();
}

for (const root of document.querySelectorAll('[data-behaviour="carousel"]')) {
  const spread = root.hasAttribute("data-spread");
  const track = root.querySelector(spread ? ".spread-carousel__track" : ".look-carousel__slides");
  if (track) enhance(root, track, spread);
}
