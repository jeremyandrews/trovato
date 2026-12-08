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
      const added = [];
      for (const node of rows ? [...rows.children] : []) {
        // A spread's rows sit in a list or table inside the target: the next
        // page's list or table continues the last one when it is the same
        // kind (no group heading between them), so the rows stay one list.
        const last = target.lastElementChild;
        const sameKind = last && last.tagName === node.tagName && last.className === node.className;
        const isList = node.tagName === "UL" || node.tagName === "OL" || node.classList.contains("spread-list__items");
        if (sameKind && isList) {
          const items = [...node.children];
          last.append(...items);
          added.push(...items);
        } else if (sameKind && node.tagName === "TABLE" && last.tBodies[0] && node.tBodies[0]) {
          const items = [...node.tBodies[0].rows];
          last.tBodies[0].append(...items);
          added.push(...items);
        } else {
          target.append(node);
          added.push(node);
        }
      }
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
