/**
 * Two corrections to Puck's own editor markup, which this editor cannot
 * change at its source, made as Puck draws it:
 *
 * - its loading spinner is a `span` carrying `aria-label` with no role,
 *   which ARIA does not allow: it is given `role="img"`, a labelled image;
 * - its outline, when the page is empty, is a list holding a `div` ("No
 *   items") where only list items may be: that list is given
 *   `role="presentation"` while it holds no item.
 *
 * The drawer headings' contrast is corrected in `editor.css`.
 */

function patch(root: ParentNode): void {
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
