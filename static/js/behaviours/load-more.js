// Kernel behaviour `load_more` (docs/design/display.md, section 2): a pager's
// next link marked [data-behaviour="load_more"] loads the next page in
// place, appending its rows to the list named by `data-target` (a CSS
// selector), moving focus to the first new row and recounting the gather's
// result summary. Without this module it is an ordinary link to the next
// page.

/**
 * A later page's section joined to those here: its rows to the list of the
 * same group, or, of a group within one already here, the section after that
 * group's last, without the headings already over it. Returns what was
 * added; nothing for a group new at every level, which goes at the end.
 */
function joinSection(here, section) {
  const path = (s) => JSON.parse(s.dataset.group || "[]");
  const same = here.find((s) => s.dataset.group === section.dataset.group);
  const list = same?.querySelector("[data-rows-list]");
  const from = section.querySelector("[data-rows-list]");
  if (list && from) {
    const items = [...from.children];
    numberOn(list, items);
    list.append(...items);
    return items;
  }
  const group = path(section);
  for (let depth = group.length - 1; depth > 0; depth -= 1) {
    const within = JSON.stringify(group.slice(0, depth));
    const last = here.filter((s) => JSON.stringify(path(s).slice(0, depth)) === within).at(-1);
    if (!last) continue;
    const headings = [...section.querySelectorAll(":scope > .spread__group-heading")];
    const own = group.slice(depth).filter((label) => label !== null).length;
    headings.slice(0, Math.max(0, headings.length - own)).forEach((heading) => heading.remove());
    last.after(section);
    return [section];
  }
  return [];
}

/**
 * `items` about to join `list` numbered on from its last row, when its rows
 * are numbered (`data-rows-numbered`): in `data-number` and on the row.
 */
function numberOn(list, items) {
  if (!list.hasAttribute("data-rows-numbered")) return;
  let number = Number.parseInt(list.lastElementChild?.dataset.number, 10) || 0;
  for (const item of items) {
    number += 1;
    item.dataset.number = String(number);
    const shown = item.querySelector("[data-row-number]");
    if (shown) shown.textContent = String(number);
  }
}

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
      let nodes = rows ? [...rows.children] : [];
      const added = [];
      // Sections that each hold a list (`[data-rows-section]`, the `map`
      // spread's): the rows of a group already here join its list, wherever
      // it is, and only a new group is appended.
      nodes = nodes.filter((node) => {
        if (!node.hasAttribute?.("data-rows-section")) return true;
        const joined = joinSection([...target.children].filter((s) => s.hasAttribute("data-rows-section")), node);
        added.push(...joined);
        return joined.length === 0;
      });
      // A spread's rows sit in a list or table inside the target: the next
      // page's first list or table continues the last one here when it is
      // the same kind (no group heading between them), so the rows stay one
      // list. Everything after it is appended as it comes.
      const first = nodes[0];
      const last = target.lastElementChild;
      const sameKind = first && last && first.tagName && last.tagName === first.tagName
        && last.className === first.className;
      const isList = sameKind && (first.tagName === "UL" || first.tagName === "OL"
        || (first.classList && first.classList.contains("spread-list__items"))
        || first.hasAttribute("data-rows-list"));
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
      // The result summary counts the rows now shown: from this page's
      // first row to the loaded page's last, of the loaded page's total.
      const summary = target.closest?.(".gather-query")
        ?.querySelector(".gather-query__summary[data-template]");
      const loaded = rows?.closest?.(".gather-query")
        ?.querySelector(".gather-query__summary[data-to]");
      if (summary && loaded) {
        summary.dataset.to = loaded.dataset.to;
        summary.dataset.total = loaded.dataset.total;
        summary.textContent = summary.dataset.template
          .replace("{from}", summary.dataset.from)
          .replace("{to}", loaded.dataset.to)
          .replace("{total}", loaded.dataset.total);
      }
      // The behaviours of the rows' spread enhance what was appended (an
      // accordion puts its buttons on the new items).
      target.dispatchEvent(new CustomEvent("display:rows-added", { bubbles: true, detail: { rows: added } }));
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
