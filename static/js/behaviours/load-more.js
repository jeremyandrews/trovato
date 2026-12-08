// Kernel behaviour `load_more` (docs/design/display.md, section 2): a pager's
// next link marked [data-behaviour="load_more"] loads the next page in
// place, appending its rows to the list named by `data-target` (a CSS
// selector) and moving focus to the first new row. Without this module it
// is an ordinary link to the next page.
// Only a page of this site is loaded in place: a link elsewhere is followed.
for (const link of document.querySelectorAll('[data-behaviour="load_more"]')) {
  const target = link.dataset.target && document.querySelector(link.dataset.target);
  if (!target) continue;
  link.addEventListener("click", async (event) => {
    if (new URL(link.href, document.baseURI).origin !== window.location.origin) return;
    event.preventDefault();
    // One page at a time: a second activation while one loads does nothing,
    // so no page is fetched or appended twice.
    if (link.getAttribute("aria-disabled") === "true") return;
    link.setAttribute("aria-disabled", "true");
    try {
      const response = await fetch(link.href, { credentials: "same-origin" });
      if (!response.ok) throw new Error(String(response.status));
      const page = new DOMParser().parseFromString(await response.text(), "text/html");
      const rows = page.querySelector(link.dataset.target);
      const nodes = rows ? [...rows.children] : [];
      const added = [];
      // A spread's rows sit in a list or table inside the target: the next
      // page's first list or table continues the last one here when it is
      // the same kind (no group heading between them), so the rows stay one
      // list. Everything after it is appended as it comes.
      const first = nodes[0];
      const last = target.lastElementChild;
      const sameKind = first && last && first.tagName && last.tagName === first.tagName
        && last.className === first.className;
      const isList = sameKind && (first.tagName === "UL" || first.tagName === "OL"
        || (first.classList && first.classList.contains("spread-list__items")));
      if (isList) {
        const items = [...first.children];
        last.append(...items);
        added.push(...items);
        nodes.shift();
      } else if (sameKind && first.tagName === "TABLE" && last.tBodies[0] && first.tBodies[0]) {
        const items = [...first.tBodies[0].rows];
        last.tBodies[0].append(...items);
        added.push(...items);
        nodes.shift();
      }
      if (nodes.length) target.append(...nodes);
      added.push(...nodes);
      // Focus moves to the first new row, so a keyboard or screen reader
      // user continues where the appended rows start.
      if (added.length) {
        added[0].setAttribute("tabindex", "-1");
        added[0].focus();
      }
      const more = page.querySelector('[data-behaviour="load_more"]');
      if (more && new URL(more.getAttribute("href"), link.href).origin === window.location.origin) {
        link.href = new URL(more.getAttribute("href"), link.href).href;
        link.removeAttribute("aria-disabled");
      } else {
        link.remove();
      }
    } catch {
      window.location.href = link.href;
    }
  });
}
