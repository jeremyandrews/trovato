/**
 * The canvas frame's stylesheets.
 *
 * The canvas is an iframe (Puck's `iframe` option) styled as the item's
 * public page is: it links the sheets the widget's `data-canvas-stylesheets`
 * lists (the shared `base.css`, the theme's sheets, the blog's compiled
 * sheet and the standard components' sheet, computed by the kernel with the
 * function `base.html` links them with), then the sheets the components on
 * the canvas declare, in the order the page links them: page order, each
 * component's after those of the components in its zones, each once. A
 * component's preview carries its sheets in a `data-pb-sheets` attribute, so
 * removing or moving a component removes or moves its sheets with it.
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

/** On a component's preview: the JSON list of the sheets it declares. */
export const SHEETS_ATTR = "data-pb-sheets";

/** The editor's own sheet: Puck's chrome inside the frame. */
const EDITOR_SHEET = "/static/css/page-builder-editor.css";

/** The site's sheets each frame document links first, in order. */
const siteSheets = new WeakMap<Document, string[]>();

/** The widget's `data-canvas-stylesheets`: a JSON list of URLs, or none. */
export function parseCanvasStylesheets(raw: string | undefined | null, base = window.location.href): string[] {
  return parseSheetList(raw, base);
}

function parseSheetList(raw: string | undefined | null, base: string): string[] {
  if (!raw) return [];
  try {
    const list = JSON.parse(raw) as unknown;
    return Array.isArray(list) ? list.filter((s): s is string => typeof s === "string" && isSameOrigin(s, base)) : [];
  } catch {
    return [];
  }
}

/**
 * Only a path on this site: the frame links nothing from elsewhere. Read as
 * the browser reads it, so a path the browser would take to another host (a
 * backslash it reads as a slash) is refused.
 */
export function isSameOrigin(href: string, base: string): boolean {
  if (!href.startsWith("/") || href.startsWith("//") || href.includes("\\")) return false;
  try {
    return new URL(href, base).origin === new URL(base).origin;
  } catch {
    return false;
  }
}

/**
 * The URL the frame resolves links against: the admin page's, whose window
 * runs the editor (the frame is a same origin `srcdoc` document).
 */
function baseOf(): string {
  return window.location.href;
}

/** Whether `link` is the editor's own sheet, served by this site. */
function isEditorSheet(link: HTMLLinkElement, base: string): boolean {
  try {
    const url = new URL(link.getAttribute("href") ?? "", base);
    return url.origin === new URL(base).origin && url.pathname === EDITOR_SHEET;
  } catch {
    return false;
  }
}

/** What `pageOrderSheets` needs of a component's preview element. */
export type Nested<T> = { contains(other: T): boolean };

/**
 * The sheets of `marked` (the previews carrying sheets, in document order),
 * in the order the page links them: each component's after those of the
 * components inside it, each sheet once.
 */
export function pageOrderSheets<T extends Nested<T>>(marked: T[], sheetsOf: (el: T) => string[]): string[] {
  const order: T[] = [];
  const open: T[] = [];
  for (const el of marked) {
    while (open.length > 0 && !open[open.length - 1].contains(el)) order.push(open.pop() as T);
    open.push(el);
  }
  while (open.length > 0) order.push(open.pop() as T);
  const out: string[] = [];
  for (const el of order) {
    for (const href of sheetsOf(el)) {
      if (!out.includes(href)) out.push(href);
    }
  }
  return out;
}

/**
 * The links the frame keeps, in order, given those it has (`current`) and
 * those it wants: `null` when they already match, so a settled frame is
 * left alone.
 */
export function linksToKeep(current: string[], want: string[]): string[] | null {
  const unique: string[] = [];
  for (const href of want) if (!unique.includes(href)) unique.push(href);
  return current.length === unique.length && current.every((href, i) => href === unique[i]) ? null : unique;
}

/** The sheets the components on the canvas declare, in the page's order. */
function componentSheets(doc: Document, base: string): string[] {
  return pageOrderSheets(Array.from(doc.querySelectorAll(`[${SHEETS_ATTR}]`)), (el) =>
    parseSheetList(el.getAttribute(SHEETS_ATTR), base),
  );
}

function enforce(doc: Document): void {
  const head = doc.head;
  if (!head) return;
  const base = baseOf();
  head.querySelectorAll<HTMLLinkElement | HTMLStyleElement>('link[rel="stylesheet"], style').forEach((el) => {
    if (el.hasAttribute(CANVAS_MARK)) return;
    if (el.tagName === "LINK" && isEditorSheet(el as HTMLLinkElement, base)) return;
    if (el.getAttribute("media") !== "not all") el.setAttribute("media", "not all");
  });

  const linked = head.querySelectorAll<HTMLLinkElement>(`link[${CANVAS_MARK}]`);
  const keep = linksToKeep(
    Array.from(linked, (link) => link.getAttribute("href") ?? ""),
    [...(siteSheets.get(doc) ?? []), ...componentSheets(doc, base)],
  );
  if (keep) {
    const present = new Map<string, HTMLLinkElement>();
    linked.forEach((link) => {
      const href = link.getAttribute("href") ?? "";
      if (keep.includes(href) && !present.has(href)) present.set(href, link);
      else link.remove();
    });
    for (const href of keep) {
      let link = present.get(href);
      if (!link) {
        link = doc.createElement("link");
        link.rel = "stylesheet";
        link.setAttribute("href", href);
        link.setAttribute(CANVAS_MARK, "");
      }
      head.appendChild(link);
    }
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
 * Keep `doc` (the canvas frame) styled by `sheets`, then the sheets of the
 * components on it, whatever Puck copies into it. Returns the function that
 * stops watching.
 */
export function keepCanvasStyles(doc: Document, sheets: string[]): () => void {
  const base = baseOf();
  siteSheets.set(
    doc,
    sheets.filter((href, i) => isSameOrigin(href, base) && sheets.indexOf(href) === i),
  );
  enforce(doc);
  const observer = new MutationObserver(() => enforce(doc));
  // Puck rewrites the head when its copies are ready, and copies the admin
  // page's head and attributes again as they change.
  observer.observe(doc.head, { childList: true, subtree: true, attributes: true, attributeFilter: ["media"] });
  observer.observe(doc.documentElement, { attributes: true });
  const components = new MutationObserver(() => enforce(doc));
  if (doc.body) {
    observer.observe(doc.body, { attributes: true });
    // Components added, removed or moved, and their previews' sheets.
    components.observe(doc.body, { childList: true, subtree: true, attributes: true, attributeFilter: [SHEETS_ATTR] });
  }
  return () => {
    observer.disconnect();
    components.disconnect();
  };
}
