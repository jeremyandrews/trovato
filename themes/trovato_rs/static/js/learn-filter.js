// The filter on /learn: narrows the cards to the ones whose title or summary
// holds every word typed, hides a section with nothing left in it, and says
// when nothing matches.
//
// Progressive enhancement. The template renders every card and leaves the
// filter box `hidden`; this script shows the box. With no script, or a
// failure before the last line, every card stays on the page.
//
// A static file because the kernel's CSP is `script-src 'self'`: no inline
// script and no `on...=` attribute. The page's language comes from
// `<html lang>`, the same signal the stylesheet uses to pick a string.
(() => {
  const root = document.querySelector("[data-docs-index]");
  if (!root) return;
  const box = root.querySelector("[data-docs-filter]");
  const input = box && box.querySelector("input");
  if (!input) return;

  const italian = document.documentElement.lang === "it";
  const status = root.querySelector("[data-docs-status]");
  const none = root.querySelector("[data-docs-none]");

  // Case and accents do not matter: "integrazione" finds "Integrazione".
  const fold = (s) =>
    s.toLocaleLowerCase().normalize("NFD").replace(/[̀-ͯ]/g, "");

  const sections = [...root.querySelectorAll("[data-docs-section]")].map((el) => ({
    el,
    jump: root.querySelector(`[data-docs-jump="${el.dataset.docsSection}"]`),
    cards: [...el.querySelectorAll("[data-docs-card]")].map((card) => ({
      el: card,
      text: fold(
        [card.querySelector("[data-docs-title]"), card.querySelector("[data-docs-summary]")]
          .filter(Boolean)
          .map((n) => n.textContent)
          .join(" "),
      ),
    })),
  }));
  const total = sections.reduce((n, s) => n + s.cards.length, 0);

  const message = (n) => {
    if (italian) return n === 1 ? "1 pagina corrisponde" : `${n} pagine corrispondono`;
    return n === 1 ? "1 page matches" : `${n} pages match`;
  };

  let announce;
  const apply = () => {
    const words = fold(input.value).split(/\s+/).filter(Boolean);
    let shown = 0;
    for (const section of sections) {
      let here = 0;
      for (const card of section.cards) {
        const match = words.every((w) => card.text.includes(w));
        card.el.hidden = !match;
        if (match) here += 1;
      }
      section.el.hidden = here === 0;
      if (section.jump) section.jump.hidden = here === 0;
      shown += here;
    }
    none.hidden = shown > 0;
    // Announced once typing pauses, so a screen reader is not read a count
    // for every key.
    clearTimeout(announce);
    announce = setTimeout(() => {
      status.textContent = words.length ? message(shown) : "";
    }, 400);
  };

  input.placeholder = (italian ? input.dataset.placeholderIt : input.dataset.placeholderEn) || "";
  input.addEventListener("input", apply);
  input.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && input.value) {
      input.value = "";
      apply();
    }
  });
  box.hidden = false;
  root.dataset.docsFilterReady = String(total);
  // A value the browser restored on back navigation applies at once.
  if (input.value) apply();
})();
