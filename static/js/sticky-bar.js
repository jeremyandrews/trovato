// The stock theme's sticky bar (templates/page.html, theme setting
// `sticky_bar`; docs/design/themes.md, "The sticky bar").
//
// Once the page's header has scrolled out of view, the bar is shown fixed
// at the top of the window; when the header is back in view it hides. It
// is fixed, so showing it moves nothing on the page.
//
// - Menu opens the main menu in a panel under the bar (a disclosure:
//   `aria-expanded`; the panel follows the button in the document, so Tab
//   goes into it; Escape closes it and focus returns to Menu; a click
//   outside, or focus leaving the bar, closes it).
// - Back to top scrolls to the top (smoothly, unless the visitor asked for
//   reduced motion) and moves focus to the page's first heading.
// - The bar never covers the focused element (WCAG 2.4.11): while it shows,
//   the page's scroll padding is its height (kept up to date as the bar's
//   height changes), focus landing under it scrolls the element clear, and
//   an element that had focus when the bar appeared, or that the bar
//   reaches when it grows, is scrolled clear too.
//   Elements in a modal dialog (the top layer, above the bar) are left
//   alone.

const bar = document.querySelector("[data-sticky-bar]");
const header = document.querySelector("body > header, .header");

if (bar && header && "IntersectionObserver" in window) {
  const root = document.documentElement;
  const inner = bar.querySelector(".sticky-bar__inner") || bar;
  const menu = bar.querySelector(".sticky-bar__menu");
  const panel = bar.querySelector(".sticky-bar__panel");
  const top = bar.querySelector(".sticky-bar__top");
  const reduced = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  const setMenu = (open, focusMenu) => {
    if (!menu || !panel) return;
    menu.setAttribute("aria-expanded", String(open));
    panel.hidden = !open;
    if (!open && focusMenu) menu.focus();
  };

  // The element `target`, if the bar covers it, scrolled clear of the bar
  // (the bar itself, not its open panel, which closes when focus leaves).
  const uncover = (target) => {
    if (bar.hidden || !(target instanceof Element) || bar.contains(target)) return;
    if (target === document.body || target.closest("dialog[open]")) return;
    const box = target.getBoundingClientRect();
    const covered = inner.getBoundingClientRect().bottom;
    if (box.top < covered && box.bottom > 0) {
      window.scrollBy({ top: box.top - covered - 8, behavior: "instant" });
    }
  };

  const pad = () => {
    root.style.scrollPaddingTop = bar.hidden ? "" : `${inner.offsetHeight}px`;
    // What else sticks to the top of the window (a list's map) clears it.
    root.style.setProperty("--sticky-bar-height", bar.hidden ? "0px" : `${inner.offsetHeight}px`);
  };

  const show = (visible) => {
    if (visible === !bar.hidden) return;
    if (!visible) {
      // Focus inside the bar goes back to the page before the bar hides.
      if (bar.contains(document.activeElement)) header.querySelector("a, button")?.focus({ preventScroll: true });
      setMenu(false, false);
    }
    bar.hidden = !visible;
    bar.classList.toggle("sticky-bar--shown", visible);
    pad();
    if (visible) uncover(document.activeElement);
  };

  new IntersectionObserver((entries) => {
    for (const entry of entries) show(!entry.isIntersecting);
  }).observe(header);

  // The bar is 44 px below the narrow breakpoint and 48 px above it: when
  // it grows, the focused element it now reaches is scrolled clear too.
  if ("ResizeObserver" in window) {
    new ResizeObserver(() => {
      pad();
      uncover(document.activeElement);
    }).observe(inner);
  }

  menu?.addEventListener("click", () => setMenu(menu.getAttribute("aria-expanded") !== "true", false));

  bar.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && menu && menu.getAttribute("aria-expanded") === "true") {
      event.preventDefault();
      setMenu(false, true);
    }
  });

  // Focus leaving the bar (Tab past the panel's last link) closes the panel,
  // which would otherwise lie over the element that took focus.
  bar.addEventListener("focusout", (event) => {
    if (!panel || panel.hidden) return;
    const to = event.relatedTarget;
    if (to instanceof Element && !bar.contains(to)) setMenu(false, false);
  });

  document.addEventListener("click", (event) => {
    if (!panel || panel.hidden) return;
    if (event.target instanceof Element && bar.contains(event.target)) return;
    setMenu(false, false);
  });

  top?.addEventListener("click", () => {
    const heading = document.querySelector("main :is(h1, h2, h3, h4, h5, h6)") || document.querySelector("h1, h2");
    window.scrollTo({ top: 0, behavior: reduced() ? "instant" : "smooth" });
    if (heading) {
      if (!heading.hasAttribute("tabindex")) heading.setAttribute("tabindex", "-1");
      heading.focus({ preventScroll: true });
    }
  });

  // A focused element the bar would cover is scrolled clear of it.
  document.addEventListener("focusin", (event) => uncover(event.target));
}
