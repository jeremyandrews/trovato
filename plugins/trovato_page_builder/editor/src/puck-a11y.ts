/**
 * Two corrections to Puck's own editor markup, which this editor cannot
 * change at its source, made as Puck draws it:
 *
 * - its loading spinner is a `span` carrying `aria-label` with no role,
 *   which ARIA does not allow: it is given `role="img"`, a labelled image;
 * - its outline, when the page is empty, is a list holding a `div` ("No
 *   items") where only list items may be: that list is given
 *   `role="presentation"` while it holds no item;
 * - the canvas frame has no title: it is given one;
 * - the canvas zoom select has no name: it is given one;
 * - a list field's add button has no name: it is given one;
 * - a list entry's summary is a draggable `role="button"` holding the
 *   entry's own Duplicate and Delete buttons, which ARIA does not allow (a
 *   button inside a button): it becomes a labelled group, still focusable
 *   and still dragged by keyboard, without the button only states.
 *
 * The drawer headings' contrast is corrected in `editor.css`.
 */

import { tr } from "./i18n";

function patch(root: ParentNode): void {
  root.querySelectorAll<HTMLIFrameElement>("iframe#preview-frame:not([title])").forEach((frame) => {
    frame.setAttribute("title", tr("Layout preview"));
  });
  root.querySelectorAll<HTMLSelectElement>('select[class*="_ViewportControls-zoomSelect_"]:not([aria-label])').forEach((select) => {
    select.setAttribute("aria-label", tr("Zoom"));
  });
  root.querySelectorAll<HTMLButtonElement>('button[class*="_ArrayField-addButton_"]:not([aria-label])').forEach((button) => {
    button.setAttribute("aria-label", tr("Add item"));
  });
  root.querySelectorAll<HTMLElement>('[class*="_ArrayFieldItem-summary_"][role="button"]').forEach((summary) => {
    summary.setAttribute("role", "group");
    summary.removeAttribute("aria-pressed");
    summary.removeAttribute("aria-grabbed");
    if (!summary.hasAttribute("aria-label")) {
      summary.setAttribute("aria-label", summary.firstChild?.textContent?.trim() || tr("Item"));
    }
  });
  root.querySelectorAll<HTMLElement>('span[class*="_Loader_"][aria-label]:not([role])').forEach((el) => {
    el.setAttribute("role", "img");
  });
  root.querySelectorAll<HTMLElement>('ul[class*="_LayerTree_"]').forEach((list) => {
    const onlyItems = Array.from(list.children).every((child) => child.tagName === "LI");
    if (onlyItems) {
      if (list.getAttribute("role") === "presentation") list.removeAttribute("role");
    } else if (list.getAttribute("role") !== "presentation") {
      list.setAttribute("role", "presentation");
    }
  });
}

/** Correct Puck's markup under `host` now and whenever it changes. */
export function patchPuckMarkup(host: HTMLElement): () => void {
  patch(host);
  const observer = new MutationObserver(() => patch(host));
  observer.observe(host, { childList: true, subtree: true });
  return () => observer.disconnect();
}
