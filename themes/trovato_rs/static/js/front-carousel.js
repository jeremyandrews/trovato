// The front page gallery as a carousel: previous and next buttons, one dot per
// slide, a counter, the arrow keys when the strip has focus. Swiping is the
// strip's own scroll snap, so touch needs nothing from here.
//
// Progressive enhancement. The config renders every slide as a `<figure>` in a
// strip that scrolls sideways; with no script that strip is the whole gallery.
// This script never lists the slides: it reads whatever `<figure>` elements
// the strip holds, so a slide is added in config alone.
//
// A static file because the kernel's CSP is `script-src 'self'`. The page's
// language comes from `<html lang>`, as in learn-filter.js. No autoplay.
(() => {
  const italian = document.documentElement.lang === "it";
  const words = italian
    ? { prev: "Immagine precedente", next: "Immagine successiva", go: (n) => `Vai all’immagine ${n}`, of: "di", controls: "Scorri le immagini" }
    : { prev: "Previous image", next: "Next image", go: (n) => `Go to image ${n}`, of: "of", controls: "Move through the images" };
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");

  for (const root of document.querySelectorAll("[data-carousel]")) {
    const track = root.querySelector("[data-carousel-track]");
    if (!track) continue;
    const slides = [...track.children].filter((el) => el.tagName === "FIGURE");
    if (slides.length < 2) continue;

    const button = (cls, label, glyph) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = `carousel__button ${cls}`;
      b.setAttribute("aria-label", label);
      b.textContent = glyph;
      return b;
    };
    const controls = document.createElement("div");
    controls.className = "carousel__controls";
    controls.setAttribute("role", "group");
    controls.setAttribute("aria-label", words.controls);
    const prev = button("carousel__prev", words.prev, "‹");
    const next = button("carousel__next", words.next, "›");
    const dots = document.createElement("div");
    dots.className = "carousel__dots";
    // Each dot is named by its slide's caption, so a screen reader hears
    // which site it goes to.
    const dotButtons = slides.map((slide, i) => {
      const caption = slide.querySelector("figcaption")?.textContent.trim();
      const d = button("carousel__dot", caption ? `${words.go(i + 1)}: ${caption}` : words.go(i + 1), "");
      d.addEventListener("click", () => go(i));
      dots.append(d);
      return d;
    });
    const counter = document.createElement("p");
    counter.className = "carousel__counter";
    counter.setAttribute("aria-live", "polite");
    controls.append(prev, dots, counter, next);
    root.append(controls);
    root.classList.add("carousel--ready");

    // The images load lazily, as the gate requires, so a visitor who stays
    // at the top of the page downloads none. Only the slides next to the one
    // showing are fetched ahead, and a jump starts fetching its target before
    // the strip moves, so the whole gallery is never pulled for one look.
    const images = slides.map((s) => s.querySelector("img"));
    const load = (i) => { const img = images[i]; if (img && img.loading !== "eager") img.loading = "eager"; };

    // One tab stop per carousel for the slides: the link of the slide that
    // is showing. The others are reached with the buttons, dots and keys.
    const links = slides.map((s) => s.querySelector("a"));

    let current = -1;
    const show = (i) => {
      if (i === current) return;
      current = i;
      counter.textContent = `${i + 1} ${words.of} ${slides.length}`;
      // aria-disabled, not disabled: a disabled button drops the keyboard
      // focus that just pressed it, and the next Tab would leave the gallery.
      prev.setAttribute("aria-disabled", String(i === 0));
      next.setAttribute("aria-disabled", String(i === slides.length - 1));
      links.forEach((a, j) => { if (a) a.tabIndex = j === i ? 0 : -1; });
      // If a slide's link had focus and the strip was swiped or scrolled
      // away from it, focus follows to the slide now showing: left behind
      // it would sit on a slide out of sight with tabindex -1.
      const active = document.activeElement;
      if (active && active !== links[i] && links.includes(active)) links[i]?.focus({ preventScroll: true });
      load(i - 1);
      load(i + 1);
      dotButtons.forEach((d, j) => {
        if (j === i) d.setAttribute("aria-current", "true");
        else d.removeAttribute("aria-current");
      });
    };
    // The slide nearest the strip's left edge is the current one.
    const nearest = () => {
      const left = track.getBoundingClientRect().left;
      let best = 0;
      let bestDistance = Infinity;
      slides.forEach((s, i) => {
        const d = Math.abs(s.getBoundingClientRect().left - left);
        if (d < bestDistance) { best = i; bestDistance = d; }
      });
      return best;
    };
    // While a button, a dot or a key moves the strip, the position shown is
    // where it is going, not each slide it passes on the way; otherwise the
    // counter, which is read aloud, would count through every one of them.
    let heading = null;
    let settle = 0;
    const arrive = () => {
      heading = null;
      clearTimeout(settle);
      show(nearest());
    };
    const go = (i) => {
      const target = Math.max(0, Math.min(slides.length - 1, i));
      heading = target;
      load(target);
      show(target);
      track.scrollTo({
        left: slides[target].offsetLeft - slides[0].offsetLeft,
        behavior: reduced.matches ? "auto" : "smooth",
      });
      // Where `scrollend` is missing, or the strip was already there and no
      // scroll happens at all, stop waiting anyway.
      clearTimeout(settle);
      settle = setTimeout(arrive, 1500);
    };

    prev.addEventListener("click", () => { if (current > 0) go(current - 1); });
    next.addEventListener("click", () => { if (current < slides.length - 1) go(current + 1); });
    // The arrow keys, Home and End, on the strip or on a slide's link. From a
    // link, focus goes with the strip to the new slide's link: left alone it
    // would sit on a slide no longer showing, and Enter would open that one.
    track.addEventListener("keydown", (e) => {
      const to = { ArrowLeft: current - 1, ArrowRight: current + 1, Home: 0, End: slides.length - 1 }[e.key];
      if (to === undefined || e.altKey || e.ctrlKey || e.metaKey) return;
      e.preventDefault();
      const target = Math.max(0, Math.min(slides.length - 1, to));
      go(target);
      if (e.target !== track) slides[target].querySelector("a, [tabindex]")?.focus({ preventScroll: true });
    });
    let pending = false;
    track.addEventListener("scroll", () => {
      if (pending) return;
      pending = true;
      requestAnimationFrame(() => {
        pending = false;
        if (heading === null) show(nearest());
        else if (nearest() === heading && Math.abs(slides[heading].getBoundingClientRect().left - track.getBoundingClientRect().left) < 2) arrive();
      });
    }, { passive: true });
    track.addEventListener("scrollend", () => { if (heading !== null) arrive(); });
    show(nearest());
  }
})();
