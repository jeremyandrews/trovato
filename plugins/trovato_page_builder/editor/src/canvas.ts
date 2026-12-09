/**
 * The canvas frame's stylesheets.
 *
 * The canvas is an iframe (Puck's `iframe` option) styled as the item's
 * public page is: it links the sheets the widget's `data-canvas-stylesheets`
 * lists (the shared `base.css`, the theme's sheets, the blog's compiled
 * sheet and the standard components' sheet, computed by the kernel with the
 * function `base.html` links them with) and every sheet a preview answer
 * declares for a component on the canvas.
 *
 * Puck copies every stylesheet of the admin page into the frame, and counts
 * on each copy loading before the canvas is ready. So the copies are kept
 * but switched off (`media="not all"`), except the editor's own sheet,
 * whose rules touch only Puck's selection outlines and drop zones. The
 * admin page's `<html>` and `<body>` attributes Puck copies are taken off
 * too, but for `lang` and `dir`, which the public page has as well.
 */

/** Marks a link the canvas added, which is kept. */
export const CANVAS_MARK = "data-pb-canvas";

/** The editor's own sheet: Puck's chrome inside the frame. */
const EDITOR_SHEET = "/static/css/page-builder-editor.css";

/** The sheets each frame document links, in order. */
const wanted = new WeakMap<Document, string[]>();

/** The widget's `data-canvas-stylesheets`: a JSON list of URLs, or none. */
export function parseCanvasStylesheets(raw: string | undefined | null): string[] {
  if (!raw) return [];
  try {
    const list = JSON.parse(raw) as unknown;
    return Array.isArray(list) ? list.filter((s): s is string => typeof s === "string" && isSameOrigin(s)) : [];
  } catch {
    return [];
  }
}

/** Only a path on this site: the frame links nothing from elsewhere. */
function isSameOrigin(href: string): boolean {
  return href.startsWith("/") && !href.startsWith("//");
}

function pathOf(doc: Document, href: string): string {
  try {
    return new URL(href, doc.baseURI).pathname;
  } catch {
    return "";
  }
}

function enforce(doc: Document): void {
  const head = doc.head;
  if (!head) return;
  head.querySelectorAll<HTMLLinkElement | HTMLStyleElement>('link[rel="stylesheet"], style').forEach((el) => {
    if (el.hasAttribute(CANVAS_MARK)) return;
    if (el.tagName === "LINK" && pathOf(doc, (el as HTMLLinkElement).href) === EDITOR_SHEET) return;
    if (el.getAttribute("media") !== "not all") el.setAttribute("media", "not all");
  });
  for (const href of wanted.get(doc) ?? []) {
    const present = Array.from(head.querySelectorAll<HTMLLinkElement>(`link[${CANVAS_MARK}]`)).some(
      (l) => l.getAttribute("href") === href,
    );
    if (present) continue;
    const link = doc.createElement("link");
    link.rel = "stylesheet";
    link.href = href;
    link.setAttribute(CANVAS_MARK, "");
    head.appendChild(link);
  }
  for (const attr of Array.from(doc.documentElement.attributes)) {
    if (attr.name !== "lang" && attr.name !== "dir") doc.documentElement.removeAttribute(attr.name);
  }
  if (doc.body) {
    for (const attr of Array.from(doc.body.attributes)) {
      if (!attr.name.startsWith("data-puck")) doc.body.removeAttribute(attr.name);
    }
  }
}

/**
 * Keep `doc` (the canvas frame) styled by `sheets` and the sheets added
 * later with `addCanvasStylesheet`, whatever Puck copies into it. Returns
 * the function that stops watching.
 */
export function keepCanvasStyles(doc: Document, sheets: string[]): () => void {
  const list = [...(wanted.get(doc) ?? [])];
  for (const href of sheets) if (isSameOrigin(href) && !list.includes(href)) list.push(href);
  wanted.set(doc, list);
  enforce(doc);
  const observer = new MutationObserver(() => enforce(doc));
  // Puck rewrites the head when its copies are ready, and copies the admin
  // page's head and attributes again as they change.
  observer.observe(doc.head, { childList: true, subtree: true, attributes: true, attributeFilter: ["media"] });
  observer.observe(doc.documentElement, { attributes: true });
  if (doc.body) observer.observe(doc.body, { attributes: true });
  return () => observer.disconnect();
}

/** Link `href`, a sheet a component on the canvas declared, in `doc` once. */
export function addCanvasStylesheet(doc: Document, href: string): void {
  if (!isSameOrigin(href)) return;
  const list = wanted.get(doc) ?? [];
  if (list.includes(href)) return;
  wanted.set(doc, [...list, href]);
  enforce(doc);
}
