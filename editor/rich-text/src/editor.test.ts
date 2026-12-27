// @vitest-environment jsdom
import { TextSelection } from "@tiptap/pm/state";
import { afterEach, describe, expect, it, vi } from "vitest";
import { linkable, type Format } from "./format";
import { open, type Opened } from "./main";
import { toolsFor } from "./schema";
import { toolbar } from "./toolbar";

// What the kernel seeds (`FilteredHtmlFilter::seeded`), as `data-formats` writes it.
const filtered: Format = {
  filter: "html",
  tags: "p br strong b em i u s h1 h2 h3 h4 h5 h6 ul ol li a blockquote pre code table caption thead tbody tr th td img hr span div".split(" "),
  attributes: {
    a: ["href", "title", "target"],
    code: ['class="language-* hljs"'],
    pre: ['class="language-*"'],
    span: ['class="hljs-*"'],
    img: ["src", "alt", "title", "width", "height"],
    td: ["colspan", "rowspan"],
    th: ["colspan", "rowspan"],
    "*": ["lang", "title"],
  },
};
const full: Format = { filter: "none" };
const page: Format = {
  filter: "html",
  tags: ["p", "h2", "h3", "a", "dl", "dt", "dd", "strong", "ul", "li"],
  attributes: { h2: ["id"], a: ["href"], "*": ["lang", "title"] },
};
const EVERY = ["bold", "italic", "strike", "code", "h2", "h3", "h4", "ul", "ol", "quote", "br", "hr", "link"];

const editors: Opened[] = [];
function edit(source: string, format: Format): Opened {
  const opened = open(source, format, document.createElement("div"));
  if (!opened) throw new Error(`not opened: ${source}`);
  editors.push(opened);
  return opened;
}
/** Replace `from` with `to` where it stands, as typing over a selection does. */
function retype({ editor }: Opened, from: string, to: string): void {
  let at = -1;
  editor.state.doc.descendants((node, pos) => {
    if (at < 0 && node.isText && node.text!.includes(from)) at = pos + node.text!.indexOf(from);
  });
  if (at < 0) throw new Error(`no ${from}`);
  editor.view.dispatch(editor.state.tr.insertText(to, at, at + from.length));
}
function select({ editor }: Opened, text: string): void {
  editor.state.doc.descendants((node, pos) => {
    const at = node.isText ? node.text!.indexOf(text) : -1;
    if (at >= 0) {
      editor.view.dispatch(editor.state.tr.setSelection(TextSelection.create(editor.state.doc, pos + at, pos + at + text.length)));
    }
  });
}

afterEach(() => {
  editors.splice(0).forEach(({ editor }) => editor.destroy());
  document.body.innerHTML = "";
});

describe("the tools of a format", () => {
  const ids = (format: Format): string[] => toolsFor(format).map((tool) => tool.id);

  it("are every one in Filtered HTML and in Full HTML, and never a first level heading", () => {
    expect(ids(filtered)).toEqual(EVERY);
    expect(ids(full)).toEqual(EVERY);
  });

  it("are a link alone where only paragraphs and links are kept", () => {
    expect(ids({ filter: "html", tags: ["p", "a"], attributes: { a: ["href"] } })).toEqual(["link"]);
  });

  it("leave out what is only partly kept", () => {
    expect(ids({ filter: "html", tags: ["p", "li", "a", "h1", "h3"], attributes: {} })).toEqual(["h3"]);
  });
});

describe("what the editor writes", () => {
  it("has nothing the format strips", () => {
    const { editor } = edit('<p>a <script>x</script><span style="color:red">b</span></p>', filtered);
    expect(editor.getHTML()).toBe("<p>a b</p>");
  });

  it("is the source itself until something changes, and again when it is undone", () => {
    const source = "<h2>A</h2>\n<p>It&rsquo;s <b>b</b>.</p>\n<ul>\n  <li>one</li>\n</ul>\n";
    const opened = edit(source, filtered);
    expect(opened.value()).toBe(source);
    retype(opened, "one", "two");
    expect(opened.value()).toBe(source.replace("one", "two"));
    opened.editor.commands.undo();
    expect(opened.value()).toBe(source);
  });

  it("equals the loaded HTML of an untouched document", () => {
    const html =
      '<h2>A</h2><p>b <strong>c</strong> <a href="/d" title="e">d</a><br>f</p><blockquote><p>g</p></blockquote><ol><li>h</li></ol><hr><p>i</p>';
    expect(edit(html, filtered).editor.getHTML().replace("<li><p>h</p></li>", "<li>h</li>")).toBe(html);
  });

  it("keeps a pasted table's text and no table", () => {
    const opened = edit("<p>x</p>", filtered);
    vi.stubGlobal("ClipboardEvent", Event); // jsdom has none
    opened.editor.view.pasteHTML("<table><tbody><tr><td>cell</td></tr></tbody></table>");
    expect(opened.value()).toContain("cell");
    expect(opened.value()).not.toMatch(/<t/);
  });

  it("changes only the changed word beside definition lists and heading ids", () => {
    const source =
      '<h2 id="rooms">Rooms</h2>\n<p>Two rooms, one   bath.</p>\n<dl>\n  <dt>Check in</dt>\n  <dd>From three</dd>\n  <dt>Pets</dt>\n  <dd><p>Yes</p></dd>\n</dl>\n';
    for (const [from, to] of [["Rooms", "Suites"], ["bath", "shower"], ["three", "four"], ["Pets", "Dogs"], ["Yes", "No"]] as const) {
      const opened = edit(source, page);
      retype(opened, from, to);
      expect(opened.value()).toBe(source.replace(from, to));
    }
  });

  it("drops heading ids and definition lists where the format keeps neither", () => {
    const opened = edit('<h2 id="a">A</h2><dl><dt>b</dt><dd>c</dd></dl>', filtered);
    retype(opened, "A", "B");
    expect(opened.value()).toBe("<h2>B</h2><p>bc</p>");
  });

  it("gives no second heading the id when one is split", () => {
    const opened = edit('<h2 id="a">one two</h2>', page);
    opened.editor.chain().setTextSelection(4).splitBlock().run();
    expect(opened.value().match(/id=/g)).toHaveLength(1);
  });

  it("writes no list number, list type or dead link the format strips", () => {
    vi.stubGlobal("ClipboardEvent", Event);
    const opened = edit("<p>x</p>", filtered);
    opened.editor.view.pasteHTML('<ol start="3" type="a"><li><a href="file:///C:/x">y</a></li></ol>');
    expect(opened.value()).toContain("<ol><li>");
    expect(opened.value()).not.toContain("<a");
    expect(opened.editor.getHTML()).not.toMatch(/start|type/);
    const numbered = { ...filtered, attributes: { ...filtered.attributes, ol: ["start"] } };
    const kept = edit('<ol start="3"><li>x</li></ol>', numbered);
    retype(kept, "x", "y");
    expect(kept.value()).toBe('<ol start="3"><li>y</li></ol>');
  });

  it("keeps the text of a page's title, as the server does", () => {
    const opened = edit("<html><head><title>Foo</title></head><body><p>x</p></body></html>", filtered);
    retype(opened, "x", "y");
    expect(opened.value()).toBe("<p>Foo</p><p>y</p>");
  });

  it("makes bold only what the page shows bold", () => {
    expect(edit("<p><b>x</b></p>", page).editor.getHTML()).toBe("<p>x</p>");
  });

  it("leaves the source alone around a space that is typed", () => {
    const source = "<h2>T&rsquo;s</h2>\n\n<p>\n  a &mdash; b\n</p>\n<p>last</p>";
    const opened = edit(source, filtered);
    retype(opened, "last", "last ");
    expect(opened.value()).toBe(source.replace("last", "last "));
  });

  it("puts one edited paragraph in a quote and leaves the rest as it was", () => {
    const source = "<p>one</p>\n<p>two</p>\n<p>three</p>";
    const opened = edit(source, filtered);
    select(opened, "two");
    opened.editor.commands.toggleBlockquote();
    expect(opened.value()).toBe("<p>one</p>\n<blockquote><p>two</p></blockquote>\n<p>three</p>");
  });

  it("writes a new list's items without paragraphs, and nothing for no text", () => {
    const opened = edit("<p>one</p>", filtered);
    opened.editor.commands.toggleBulletList();
    expect(opened.value()).toBe("<ul><li>one</li></ul>");
    opened.editor.commands.clearContent();
    expect(opened.value()).toBe("");
  });

  it("reads back as the document it was written from, whatever was edited", () => {
    const opened = edit("Bare text<p>a <em>b <a href='/c'>c</a></em></p><ul><li>d<ul><li>e</li></ul></li></ul>", filtered);
    opened.editor.chain().setTextSelection(4).splitBlock().run();
    const again = edit(opened.value(), filtered);
    expect(again.editor.getJSON()).toEqual(opened.editor.getJSON());
  });
});

describe("HTML the format keeps and the editor cannot", () => {
  it.each([
    ["an image", '<p>a <img src="/b.png" alt="b"></p>', filtered],
    ["a table", "<table><tbody><tr><td>a</td></tr></tbody></table>", filtered],
    ["a code block", "<pre><code>a</code></pre>", filtered],
    ["a first level heading", "<h1>a</h1>", filtered],
    ["an underline", "<p><u>a</u></p>", filtered],
    ["a language", '<p lang="it">a</p>', filtered],
    ["a class in Full HTML", '<p class="lead">a</p>', full],
    ["a class the format keeps beside one it does not", '<p><span class="hljs-x other">a</span></p>', filtered],
    ["an empty anchor", '<p><a title="x"></a>a</p>', filtered],
    ["a heading in a list item", "<ul><li><h2>a</h2></li></ul>", filtered],
    ["line breaks the format shows", "a\nb", { ...filtered, newlines: true }],
  ])("is not opened: %s", (_what, source, format) => {
    expect(open(source, format, document.createElement("div"))).toBeNull();
  });

  it("does not count what is only spelled differently", () => {
    edit("<p><b>a</b><i>b</i><span>c</span> <strong>d <a href='/e'>e</a></strong><a href='/f'><code>f</code></a></p>", filtered);
  });
});

describe("a link", () => {
  it("goes nowhere the server would strip", () => {
    for (const address of ["javascript:alert(1)", " java\tscript:alert(1)", "data:text/html,x", "JAVASCRIPT:x", "nonsense:x", "file:///C:/x", "https://a b.com/", "http://x.com:99999/", "https://"]) {
      expect(linkable(address), address).toBe(false);
    }
    for (const address of ["https://example.com", "/about", "#top", "mailto:a@example.com", "page?x=a:b"]) {
      expect(linkable(address), address).toBe(true);
    }
  });

  it("is refused in the dialog with a message, then made", () => {
    HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) { this.open = true; };
    HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) { this.open = false; };
    const opened = edit("<p>go here</p>", filtered);
    select(opened, "here");
    const strings = { bad_address: "Not that one." };
    toolbar(opened.editor, toolsFor(filtered), filtered, "Body", strings).openLink();
    const address = document.querySelector<HTMLInputElement>("dialog input[type=text]")!;
    const form = document.querySelector<HTMLFormElement>("dialog form")!;
    const submit = (): boolean => form.dispatchEvent(new Event("submit", { cancelable: true }));
    address.value = "javascript:alert(1)";
    submit();
    expect(document.querySelector("[role=alert]")!.textContent).toBe("Not that one.");
    expect(opened.value()).toBe("<p>go here</p>");
    address.value = "https://example.com";
    document.querySelector<HTMLInputElement>("dialog input[type=checkbox]")!.checked = true;
    submit();
    expect(opened.value()).toBe('<p>go <a href="https://example.com" target="_blank">here</a></p>');
  });
});

describe("the toolbar", () => {
  it("is one tab stop that arrow keys, Home and End move within", () => {
    const { editor } = edit("<p>a</p>", filtered);
    const { element } = toolbar(editor, toolsFor(filtered), filtered, "Body", { toolbar: "Formatting for {label}" });
    document.body.append(element);
    expect(element.getAttribute("aria-label")).toBe("Formatting for Body");
    const buttons = [...element.querySelectorAll("button")];
    const press = (key: string): void => void document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
    buttons[0]!.focus();
    for (const [key, at] of [["ArrowRight", 1], ["End", 12], ["ArrowRight", 0], ["ArrowLeft", 12], ["Home", 0]] as const) {
      press(key);
      expect(document.activeElement, key).toBe(buttons[at]);
      expect(buttons.filter((b) => b.tabIndex === 0)).toEqual([buttons[at]]);
    }
  });

  it("says which marks the selection has", () => {
    const opened = edit("<p>a <strong>b</strong></p>", filtered);
    const bar = toolbar(opened.editor, toolsFor(filtered), filtered, "Body", {});
    const bold = bar.element.querySelector("button")!;
    expect(bold.getAttribute("aria-pressed")).toBe("false");
    select(opened, "b");
    bar.refresh();
    expect(bold.getAttribute("aria-pressed")).toBe("true");
  });
});

describe("the field", () => {
  function field(value: string, format = "html"): { textarea: HTMLTextAreaElement; select: HTMLSelectElement } {
    document.body.innerHTML = `<form><label for="body">Body</label><textarea id="body" name="body" required aria-describedby="h"></textarea>
      <select name="body_format"><option value="html">H</option><option value="plain">P</option></select></form>`;
    const textarea = document.querySelector("textarea")!;
    textarea.value = value;
    textarea.dataset.richText = "Body";
    textarea.dataset.formats = JSON.stringify({ html: filtered, plain: { filter: "escape" } });
    textarea.dataset.strings = JSON.stringify({ plain: "Plain.", lost: "Lost." });
    const select = document.querySelector("select")!;
    select.value = format;
    return { textarea, select };
  }
  const mounted = (): Promise<void> => vi.waitFor(() => expect(document.querySelector("[data-rich-text-ready]")).toBeTruthy());

  it("is edited beside its textarea, which is sent as it was until it changes", async () => {
    const { textarea } = field("<p>a</p>\n");
    await mounted();
    const text = document.querySelector("[role=textbox]")!;
    expect(textarea.hidden && !textarea.required).toBe(true);
    expect(textarea.value).toBe("<p>a</p>\n");
    expect(document.getElementById(text.getAttribute("aria-labelledby")!)!.textContent).toBe("Body");
    expect(text.getAttribute("aria-describedby")).toBe("h");
    (text as unknown as { editor: Opened["editor"] }).editor.commands.insertContentAt(2, "b");
    expect(textarea.value).toBe("<p>ab</p>\n");
  });

  it("is the textarea in a plain format, with the text unconverted, and the editor again in an HTML one", async () => {
    const { textarea, select } = field("<p>a</p>", "plain");
    await mounted();
    const hint = document.querySelector("#body-editor-hint")!;
    expect([textarea.hidden, textarea.required, textarea.value, hint.textContent]).toEqual([false, true, "<p>a</p>", "Plain."]);
    expect(textarea.getAttribute("aria-describedby")).toBe("h body-editor-hint");
    select.value = "html";
    select.dispatchEvent(new Event("change"));
    expect(textarea.hidden).toBe(true);
    select.value = "plain";
    select.dispatchEvent(new Event("change"));
    expect(textarea.hidden).toBe(false);
    expect(document.querySelector("[role=textbox]")).toBeNull();
  });

  it.each(['<p>a</p><img src="/b.png">', "<table><tbody><tr><td>a</td></tr></tbody></table>"])(
    "is the textarea, which keeps every edit, when the editor would lose %s",
    async (source) => {
      const { textarea } = field(source);
      await mounted();
      expect(textarea.hidden).toBe(false);
      expect(document.querySelector("#body-editor-hint")!.textContent).toBe("Lost.");
      textarea.value = source.replace(">a<", ">edited<");
      textarea.dispatchEvent(new Event("input", { bubbles: true }));
      expect(textarea.value).toBe(source.replace(">a<", ">edited<"));
    },
  );

  it("follows the format a page gone back to has restored", async () => {
    const { textarea, select } = field("<p>a</p>");
    await mounted();
    select.value = "plain";
    window.dispatchEvent(new Event("pageshow"));
    expect(textarea.hidden).toBe(false);
    select.value = "html";
    window.dispatchEvent(new Event("pageshow"));
    expect(textarea.hidden).toBe(true);
  });

  it("is the textarea in a format that keeps no paragraphs", async () => {
    const { textarea } = field("One");
    textarea.dataset.formats = JSON.stringify({ html: { filter: "html", tags: ["strong", "a", "br"] } });
    await mounted();
    expect(textarea.hidden).toBe(false);
    expect(document.querySelector("[role=textbox]")).toBeNull();
  });

  it("shows what something else writes to it", async () => {
    const { textarea } = field("<p>a</p>");
    await mounted();
    textarea.value = "<p>from the assistant</p>";
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
    expect(document.querySelector("[role=textbox]")!.textContent).toBe("from the assistant");
  });
});
