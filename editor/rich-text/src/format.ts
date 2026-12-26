// What a text format keeps, as the server declares it in `data-formats`, and
// the two questions the editor asks of stored HTML: what is left of it once
// the format has cleaned it, and whether the editor would write all of that
// back. The server's filter is the security boundary; nothing here is.

export interface Format {
  filter: "html" | "none" | "escape" | "markdown";
  /** The tags an `html` format keeps. */
  tags?: string[];
  /** Attribute declarations by tag: `href`, or `target="_blank"`. `*` holds
   * the attributes kept on every tag. */
  attributes?: Record<string, string[]>;
  /** The format turns each line break of the source into `<br>`. */
  newlines?: boolean;
}

const REMOVED = ["script", "style"];

export function keepsTag(format: Format, tag: string): boolean {
  if (REMOVED.includes(tag)) return false;
  return format.filter === "none" || (format.filter === "html" && (format.tags ?? []).includes(tag));
}

/** Whether `format` keeps `name="value"` on `tag`. */
export function keepsAttribute(format: Format, tag: string, name: string, value: string): boolean {
  if (/^on/.test(name) || (tag === "a" && name === "href" && !linkable(value))) return false;
  // Full HTML keeps more than the editor writes, but not a list's `type`.
  if (format.filter === "none") return !(tag === "ol" && name === "type");
  const declared = [...(format.attributes?.[tag] ?? []), ...(format.attributes?.["*"] ?? [])];
  return declared.some((text) => {
    const [, declaredName, list] = /^([^=]+?)(?:\s*=\s*"(.*)")?$/.exec(text.trim()) ?? [];
    if (declaredName !== name) return false;
    if (list === undefined) return true;
    const allowed = list.split(/\s+/);
    // `class` holds a list of values, any other attribute one. The server
    // drops the classes it does not allow and keeps the rest.
    return (name === "class" ? value.split(/\s+/).filter(Boolean) : [value]).some((one) =>
      allowed.some((a) => (a.endsWith("*") ? one.length >= a.length && one.startsWith(a.slice(0, -1)) : a === one)),
    );
  });
}

/** The schemes the server's filter keeps in a link (ammonia's own list). */
const SCHEMES =
  "bitcoin ftp ftps geo http https im irc ircs magnet mailto mms mx news nntp openpgp4fpr sip sms smsto ssh tel url webcal wtai xmpp".split(" ");

/** Whether a link to `address` survives the server's filter: a relative one
 * does, and one with a scheme it keeps that reads as an address. */
export function linkable(address: string): boolean {
  // A browser ignores the control characters and spaces that hide a scheme.
  const named = /^([a-z][a-z0-9+.-]*):/i.exec(address.replace(/[\u0000-\u0020]/g, ""));
  if (!named) return true;
  try {
    new URL(address);
  } catch {
    return false;
  }
  return SCHEMES.includes(named[1]!.toLowerCase());
}

/** `html` read as the server reads it: inside a `div`, not as a page, where a
 * leading `title` would leave the body. Nothing in it runs or loads. */
export function parse(html: string): HTMLElement {
  const root = new DOMParser().parseFromString("", "text/html").createElement("div");
  root.innerHTML = html;
  return root;
}

const ALIASES: Record<string, string> = { b: "strong", i: "em" };

/** `html` as the format leaves it, with `b` and `i` as the editor writes them,
 * and whether the format removed anything. */
export function clean(html: string, format: Format): { body: HTMLElement; stripped: boolean } {
  const body = parse(html);
  let stripped = false;
  const comments = body.ownerDocument.createTreeWalker(body, NodeFilter.SHOW_COMMENT);
  const found: Node[] = [];
  while (comments.nextNode()) found.push(comments.currentNode);
  for (const comment of found) {
    (comment as Comment).remove();
    stripped = true;
  }
  for (let element of [...body.querySelectorAll("*")]) {
    const alias = ALIASES[element.localName];
    if (alias && keepsTag(format, element.localName) && keepsTag(format, alias)) {
      const renamed = body.ownerDocument.createElement(alias);
      for (const { name, value } of [...element.attributes]) renamed.setAttribute(name, value);
      renamed.append(...element.childNodes);
      element.replaceWith(renamed);
      element = renamed;
    }
    const tag = element.localName;
    if (!keepsTag(format, tag)) {
      if (REMOVED.includes(tag)) element.remove();
      else element.replaceWith(...element.childNodes);
      stripped = true;
      continue;
    }
    for (const { name, value } of [...element.attributes]) {
      // The server writes every link's `rel` itself.
      if (tag === "a" && name === "rel") element.removeAttribute(name);
      else if (!keepsAttribute(format, tag, name, value)) {
        element.removeAttribute(name);
        stripped = true;
      }
    }
  }
  return { body, stripped };
}

const INLINE = ["strong", "em", "s", "code", "a"];

function signature(element: Element): string {
  const attributes = [...element.attributes].map((a) => `${a.name}=${JSON.stringify(a.value)}`).sort();
  return [element.localName, ...attributes].join(" ");
}

/** What `root` says, as a list two documents share when they differ only in
 * the order of nested marks, in spaces between blocks, and in a `p` around
 * text that has a block of its own anyway. */
function outline(root: Element): string[] {
  const out: { edge?: string; marks?: string; text?: string }[] = [];
  const walk = (node: Node, marks: string[]): void => {
    if (node.nodeType === Node.TEXT_NODE) {
      let text = (node.textContent ?? "").replace(/[ \t\r\n\f]+/g, " ");
      const last = out[out.length - 1];
      if (text.startsWith(" ") && (!last || last.edge !== undefined || last.text?.endsWith(" "))) text = text.slice(1);
      if (!text) return;
      const key = [...new Set(marks)].sort().join("|");
      if (last?.marks === key) last.text += text;
      else out.push({ marks: key, text });
      return;
    }
    const element = node as Element;
    const tag = element.localName;
    const bare = element.attributes.length === 0;
    if (tag === "span" && bare) {
      element.childNodes.forEach((child) => walk(child, marks));
    } else if (INLINE.includes(tag) && element.textContent) {
      element.childNodes.forEach((child) => walk(child, [...marks, signature(element)]));
    } else if (tag === "p" && bare && element.childNodes.length) {
      out.push({ edge: "" });
      element.childNodes.forEach((child) => walk(child, marks));
      out.push({ edge: "" });
    } else {
      out.push({ edge: `<${signature(element)}` });
      element.childNodes.forEach((child) => walk(child, marks));
      out.push({ edge: ">" });
    }
  };
  root.childNodes.forEach((child) => walk(child, []));
  return out
    .map((item, i) => {
      if (item.edge !== undefined) return item.edge;
      const next = out[i + 1];
      const text = !next || next.edge !== undefined ? item.text!.replace(/ $/, "") : item.text!;
      return text && `${item.marks}:${text}`;
    })
    // An added paragraph shows only where it parts two runs of text.
    .filter((item, i, all) => {
      if (item !== "") return true;
      const before = all.slice(0, i).reverse().find(Boolean);
      const after = all.slice(i + 1).find(Boolean);
      return all[i - 1] !== "" && isText(before) && isText(after);
    });
}

function isText(item: string | undefined): boolean {
  return item !== undefined && item !== ">" && !item.startsWith("<");
}

/** Whether `written`, the editor's own HTML, lacks something of `kept`. */
export function loses(kept: Element, written: Element): boolean {
  return JSON.stringify(outline(kept)) !== JSON.stringify(outline(written));
}
