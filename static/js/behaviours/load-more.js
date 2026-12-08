// Kernel behaviour `load_more` (docs/design/display.md, section 2): a pager's
// next link marked [data-behaviour="load_more"] loads the next page in
// place, appending its rows to the list named by `data-target` (a CSS
// selector). Without this module it is an ordinary link to the next page.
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
      if (rows) target.append(...rows.children);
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
