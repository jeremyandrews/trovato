// The section menu (templates/elements/tile--section_menu.html; the
// `section_menu` tile, docs/design/themes.md, "The sticky bar"). Loaded only
// on a page that draws one, once however many it draws.
//
// - The marked link (`aria-current="true"`) is the section whose heading most
//   recently passed under the sticky bar's line: the bar's bottom when the
//   theme has a bar, the top of the window when it has none. At the end of the
//   page the last section is marked. Every menu on the page marks the same
//   section, so one in the bar and one in the page agree.
// - Heading positions are read at most once per animation frame, and only
//   after the page has scrolled or changed size.
// - Choosing a link marks it at once and holds that mark while the page
//   scrolls there, so the sections in between never flash by. The scroll
//   ends with the heading just clear of the bar, focus on the heading, the
//   address naming it; smooth unless the visitor asked for reduced motion.
//   A scroll the visitor stops or takes over on the way marks the section
//   where the page comes to rest.
// - A menu that scrolls sideways (the one line in the bar) keeps its marked
//   link in view by moving only itself, never the page.
// Without script every menu is a plain list of links that jump to their
// headings.

const menus = [...document.querySelectorAll("[data-section-menu]")];
const links = menus.flatMap((menu) => [...menu.querySelectorAll('a[href^="#"]')]);

/** The id a menu link points at. */
const idOf = (link) => {
  try {
    return decodeURIComponent(link.hash.slice(1));
  } catch {
    return link.hash.slice(1);
  }
};

const sections = [...new Set(links.map(idOf))]
  .map((id) => document.getElementById(id))
  .filter(Boolean)
  .sort((a, b) => (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1));

if (sections.length > 0) {
  const bar = document.querySelector("[data-sticky-bar]");
  const inner = bar?.querySelector(".sticky-bar__inner") || bar;
  // The space left between the bar (or the window's top) and a heading
  // scrolled to; a heading this close to the line has passed under it.
  const GAP = 8;
  const reduced = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  // The bar's height while it is hidden (it shows once the header scrolls
  // away), measured without drawing it, so the line stays where it will be.
  let hiddenHeight = 0;
  const measureHidden = () => {
    if (!bar || !inner || !bar.hidden) return;
    bar.classList.add("section-menu-measure");
    bar.hidden = false;
    hiddenHeight = inner.getBoundingClientRect().height;
    bar.hidden = true;
    bar.classList.remove("section-menu-measure");
  };

  /** Where a heading passes under: the bar's bottom, or the window's top. */
  const line = () => {
    if (!bar || !inner) return 0;
    if (bar.hidden) return hiddenHeight;
    return Math.max(0, inner.getBoundingClientRect().bottom);
  };

  let marked = null;
  let barShown = bar ? !bar.hidden : false;

  /** A menu's marked link scrolled into view inside the menu alone. */
  const keepInView = (link) => {
    const list = link.closest(".section-menu__list") || link.parentElement?.parentElement;
    if (!list || list.scrollWidth <= list.clientWidth) return;
    const box = link.getBoundingClientRect();
    const frame = list.getBoundingClientRect();
    if (frame.width === 0) return;
    const pad = 16;
    let by = 0;
    if (box.left < frame.left + pad) by = box.left - frame.left - pad;
    else if (box.right > frame.right - pad) by = box.right - frame.right + pad;
    if (by !== 0) list.scrollBy({ left: by, behavior: "instant" });
  };

  // Each menu marks its own link for the section being read or, when it
  // does not list that section (a third level heading in a menu of second
  // level ones), the last of its links before it, so every menu agrees.
  // Worked out once: for each menu, the link it marks for each section.
  const order = new Map(sections.map((section, at) => [section.id, at]));
  const menuMarks = menus.map((menu) => {
    const own = new Array(sections.length).fill(null);
    for (const link of menu.querySelectorAll('a[href^="#"]')) {
      const at = order.get(idOf(link));
      if (at !== undefined && !own[at]) own[at] = link;
    }
    for (let at = 1; at < own.length; at += 1) if (!own[at]) own[at] = own[at - 1];
    return { own, shown: null };
  });
  const mark = (section) => {
    if (section === marked) return;
    marked = section;
    const at = section ? order.get(section.id) : -1;
    for (const menu of menuMarks) {
      const chosen = at >= 0 ? menu.own[at] : null;
      if (chosen === menu.shown) continue;
      menu.shown?.removeAttribute("aria-current");
      menu.shown = chosen;
      if (chosen) {
        chosen.setAttribute("aria-current", "true");
        keepInView(chosen);
      }
    }
  };
  /** Every menu's marked link scrolled back into view inside its menu. */
  const keepAllInView = () => {
    for (const menu of menuMarks) if (menu.shown) keepInView(menu.shown);
  };

  // A link chosen: its section stays marked until the scroll there ends
  // (`pinned`), and then for as long as the page stays where it came to
  // rest (`held`, at `heldAt`).
  let pinned = null;
  let destination = 0;
  let held = null;
  let heldAt = 0;

  /** The section the page's scroll position says is being read. */
  const current = () => {
    const root = document.documentElement;
    const top = window.scrollY;
    if (top > 0 && top + window.innerHeight >= root.scrollHeight - 2) {
      return sections[sections.length - 1];
    }
    const at = line() + GAP + 2;
    // The headings are in page order, so their tops rise in order: the last
    // one at or above the line is found by halving, reading only a few.
    let low = 0;
    let high = sections.length;
    while (low < high) {
      const mid = (low + high) >> 1;
      if (sections[mid].getBoundingClientRect().top <= at) low = mid + 1;
      else high = mid;
    }
    return low > 0 ? sections[low - 1] : null;
  };

  const update = () => {
    if (bar) {
      const shown = !bar.hidden;
      if (shown !== barShown) {
        barShown = shown;
        // The bar's copy of the marked link was not drawn until now.
        if (shown && marked) keepAllInView();
      }
    }
    if (pinned) return;
    if (held) {
      if (Math.abs(window.scrollY - heldAt) < 2) return;
      held = null;
    }
    mark(current());
  };

  // At most one reading of the headings per frame.
  let frame = 0;
  const schedule = () => {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      update();
      if (resized) {
        resized = false;
        keepAllInView();
      }
    });
  };

  /** The scroll a chosen link started has ended, where it was going or not. */
  const settle = () => {
    if (!pinned) return;
    const arrived = Math.abs(window.scrollY - destination) < 2;
    const section = pinned;
    pinned = null;
    if (arrived) {
      held = section;
      heldAt = window.scrollY;
      mark(section);
    } else {
      schedule();
    }
  };

  // Where the scroll ends: `scrollend` where the browser has it, else a
  // pause in the scroll events.
  let quiet = 0;
  const hasScrollEnd = "onscrollend" in window;
  const scrolled = () => {
    schedule();
    if (!hasScrollEnd && pinned) {
      clearTimeout(quiet);
      quiet = setTimeout(settle, 150);
    }
  };
  window.addEventListener("scroll", scrolled, { passive: true });
  if (hasScrollEnd) window.addEventListener("scrollend", settle);

  // The visitor taking over the scroll lets go of the chosen link at once.
  const takeOver = () => {
    if (!pinned) return;
    pinned = null;
    schedule();
  };
  for (const type of ["wheel", "touchstart"]) window.addEventListener(type, takeOver, { passive: true });
  window.addEventListener("keydown", (event) => {
    if (["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "].includes(event.key)) takeOver();
  });

  // A new width may leave a marked link outside its menu's visible part.
  let resized = false;
  window.addEventListener("resize", () => {
    measureHidden();
    resized = true;
    schedule();
  });

  /** Scroll `section` clear of the bar, with focus on it. */
  const go = (section, { focus = true, smooth = true } = {}) => {
    const root = document.documentElement;
    const room = (bar && inner ? (bar.hidden ? hiddenHeight : inner.getBoundingClientRect().height) : 0) + GAP;
    const most = Math.max(0, root.scrollHeight - window.innerHeight);
    const top = Math.min(most, Math.max(0, section.getBoundingClientRect().top + window.scrollY - room));
    held = null;
    pinned = section;
    destination = top;
    mark(section);
    if (focus) {
      if (!section.hasAttribute("tabindex")) section.setAttribute("tabindex", "-1");
      section.focus({ preventScroll: true });
    }
    window.scrollTo({ top, behavior: smooth && !reduced() ? "smooth" : "instant" });
    // Already there, or there at once: nothing more will scroll.
    if (Math.abs(window.scrollY - top) < 2) settle();
    else if (!hasScrollEnd) quiet = setTimeout(settle, 150);
  };

  for (const link of links) {
    link.addEventListener("click", (event) => {
      if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      const section = document.getElementById(idOf(link));
      if (!section) return;
      event.preventDefault();
      if (location.hash !== link.hash) history.pushState(null, "", link.hash);
      go(section);
    });
  }

  measureHidden();
  // A page opened at one of its sections: put it clear of the bar.
  const opened = location.hash && document.getElementById(idOf({ hash: location.hash }));
  if (opened && sections.includes(opened)) {
    requestAnimationFrame(() => go(opened, { focus: false, smooth: false }));
  } else {
    schedule();
  }
}
