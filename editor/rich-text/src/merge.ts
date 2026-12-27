// Put an edit back into the source it was made to. The editor writes its own
// spelling of a whole document (no line breaks between blocks, `’` for
// `&rsquo;`), so writing that back would change every line of a page to fix
// one word. This finds what changed between two of the editor's documents and
// makes only that change in the stored source.

const TOKEN = /<(?:"[^"]*"|'[^']*'|[^'">])*>|[ \t\r\n\f]+|[^ \t\r\n\f<]+|</g;
const MOST_CELLS = 4_000_000;

function tokens(html: string): string[] {
  return html.match(TOKEN) ?? [];
}

const isTag = (token: string): boolean => /^<[/a-z]/i.test(token);
const isSpace = (token: string): boolean => /^[ \t\r\n\f]/.test(token);

/** What a token says, however it is spelled. */
function meaning(token: string, scratch: HTMLElement): string {
  if (isSpace(token)) return " ";
  if (isTag(token)) {
    const end = /^<\/\s*([a-z0-9]+)/i.exec(token);
    const name = (end ?? /^<([a-z0-9]+)/i.exec(token))?.[1]?.toLowerCase() ?? token;
    const tag = name === "b" ? "strong" : name === "i" ? "em" : name;
    if (end) return `</${tag}`;
    scratch.innerHTML = token;
    const attributes = [...(scratch.firstElementChild?.attributes ?? [])]
      .filter((a) => a.name !== "rel")
      .map((a) => `${a.name}=${a.value}`)
      .sort();
    return [`<${tag}`, ...attributes].join(" ");
  }
  if (!token.includes("&")) return token;
  scratch.innerHTML = token;
  return scratch.textContent ?? token;
}

/** For each token of `written`, the token of `source` it came from, or -1. */
function align(source: string[], written: string[], scratch: HTMLElement): number[] | null {
  const map = new Array<number>(written.length).fill(-1);
  const said = source.map((token) => meaning(token, scratch));
  const says = written.map((token) => meaning(token, scratch));
  let i = 0;
  let j = 0;
  while (i < source.length && j < written.length) {
    if (said[i] === says[j]) map[j++] = i++;
    else if (isSpace(source[i]!)) i++;
    else if (says[j] === "<p" || says[j] === "</p" || isSpace(written[j]!)) j++;
    else if (isTag(source[i]!)) i++;
    else if (isTag(written[j]!)) j++;
    else return null;
  }
  return map;
}

/** The changes from `a` to `b`: tokens `from` to `to` of `a` became `text`. */
function changes(a: string[], b: string[]): { from: number; to: number; text: string }[] {
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  const n = endA - start;
  const m = endB - start;
  if (!n && !m) return [];
  if (n * m > MOST_CELLS) return [{ from: start, to: endA, text: b.slice(start, endB).join("") }];
  const width = m + 1;
  const common = new Uint32Array((n + 1) * width);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      common[i * width + j] =
        a[start + i] === b[start + j]
          ? common[(i + 1) * width + j + 1]! + 1
          : Math.max(common[(i + 1) * width + j]!, common[i * width + j + 1]!);
    }
  }
  const out: { from: number; to: number; text: string }[] = [];
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if (i < n && j < m && a[start + i] === b[start + j]) {
      i++;
      j++;
      continue;
    }
    const change = { from: start + i, to: start + i, text: "" };
    while ((i < n || j < m) && !(i < n && j < m && a[start + i] === b[start + j])) {
      if (j >= m || (i < n && common[(i + 1) * width + j]! >= common[i * width + j + 1]!)) i++;
      else change.text += b[start + j++];
    }
    change.to = start + i;
    out.push(change);
  }
  return out;
}

/** `source` with the edit that took `before` to `after`, both the editor's
 * own HTML, or null when it cannot be placed. The caller checks that the
 * result still reads as `after`. */
export function merge(source: string, before: string, after: string): string | null {
  const scratch = new DOMParser().parseFromString("", "text/html").body;
  const from = tokens(source);
  const base = tokens(before);
  const map = align(from, base, scratch);
  if (!map) return null;
  let out = "";
  let done = 0;
  for (const change of changes(base, tokens(after))) {
    const replaced = map.slice(change.from, change.to).filter((at) => at >= 0);
    let start: number;
    let end: number;
    if (replaced.length) {
      start = replaced[0]!;
      end = replaced[replaced.length - 1]! + 1;
    } else {
      const next = map.slice(change.to).find((at) => at >= 0);
      const last = map.slice(0, change.from).filter((at) => at >= 0).pop();
      // A block that opens here goes after the line break before it.
      start = end = /^<[a-z]/i.test(change.text) && next !== undefined ? next : last === undefined ? 0 : last + 1;
    }
    if (start < done) return null;
    out += from.slice(done, start).join("") + change.text;
    done = end;
  }
  return out + from.slice(done).join("");
}
