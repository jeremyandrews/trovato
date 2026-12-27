// The rich text editor of a long text field. The `textarea` stays the form's
// field: this hides it, edits beside it, and writes back to it only once the
// person has changed something. Whenever it cannot do that faithfully (the
// format is not HTML, the text holds HTML it would lose, or anything throws)
// the textarea is what is edited, as it is without JavaScript.
import { Editor, getSchema, type Extensions } from "@tiptap/core";
import { DOMParser as DocumentParser, type Node as DocumentNode } from "@tiptap/pm/model";
import { clean, keepsTag, loses, parse, type Format } from "./format";
import { merge } from "./merge";
import { extensionsFor, toolsFor } from "./schema";
import { toolbar, type Strings } from "./toolbar";

const WIDGET = "textarea[data-rich-text]";

function read(body: HTMLElement, extensions: Extensions): DocumentNode {
  return DocumentParser.fromSchema(getSchema(extensions)).parse(body);
}

/** The editor's document as it is stored: an item or a definition that holds
 * one paragraph is written without the `p`, as people write lists. */
export function write(editor: Editor): string {
  if (editor.isEmpty) return "";
  const body = parse(editor.getHTML());
  for (const p of body.querySelectorAll("li > p:first-child, dd > p:first-child")) {
    if (p.childNodes.length && !p.parentElement!.querySelector(":scope > p ~ p")) p.replaceWith(...p.childNodes);
  }
  return body.innerHTML;
}

export interface Opened {
  editor: Editor;
  /** The text to store: the source itself until something changes. */
  value: () => string;
}

/** An editor in `element` on `source`, or null when it would lose something
 * the format keeps. */
export function open(
  source: string,
  format: Format,
  element: HTMLElement,
  attributes: Record<string, string> = {},
): Opened | null {
  // Each of its line breaks shows on the page, and the editor keeps none.
  if (format.newlines && source.trim().includes("\n")) return null;
  const extensions = extensionsFor(format);
  const { body, stripped } = clean(source, format);
  const editor = new Editor({
    element,
    extensions,
    content: read(body, extensions).toJSON(),
    injectCSS: false,
    editorProps: { attributes },
  });
  const before = write(editor);
  if (loses(body, parse(before))) {
    editor.destroy();
    return null;
  }
  const value = (): string => {
    const after = write(editor);
    if (after === before) return source;
    const merged = after && !stripped ? merge(source, before, after) : null;
    const says = (html: string): string => JSON.stringify(read(clean(html, format).body, extensions).toJSON());
    return merged !== null && says(merged) === says(after) ? merged : after;
  };
  return { editor, value };
}

function attach(textarea: HTMLTextAreaElement): void {
  if (textarea.dataset.richTextReady) return;
  textarea.dataset.richTextReady = "true";
  const formats = JSON.parse(textarea.dataset.formats ?? "{}") as Record<string, Format>;
  const strings = JSON.parse(textarea.dataset.strings ?? "{}") as Strings;
  const named = textarea.form?.elements.namedItem(`${textarea.name}_format`);
  const select = named instanceof HTMLSelectElement ? named : null;
  // A field with no format to choose (a translation) has the one it is stored in.
  const chosen = (): Format | undefined => formats[select?.value ?? Object.keys(formats)[0] ?? ""];
  const label = document.querySelector<HTMLLabelElement>(`label[for="${CSS.escape(textarea.id)}"]`);
  // The label as it is shown, translated, without the "(required)" beside it.
  const name = label?.firstChild?.textContent?.trim() || (textarea.dataset.richText ?? "");
  const required = textarea.required;
  const describedBy = textarea.getAttribute("aria-describedby");

  const hint = document.createElement("p");
  hint.id = `${textarea.id}-editor-hint`;
  hint.className = "form-item__description";
  hint.setAttribute("role", "status");
  textarea.after(hint);
  let box: HTMLElement | null = null;
  let opened: Opened | null = null;
  let shown = "";
  let started = select?.value;

  const plain = (why: string): void => {
    opened?.editor.destroy();
    box?.remove();
    opened = box = null;
    textarea.hidden = false;
    textarea.required = required;
    hint.textContent = why;
    const described = [describedBy, why && hint.id].filter(Boolean).join(" ");
    if (described) textarea.setAttribute("aria-describedby", described);
    else textarea.removeAttribute("aria-describedby");
  };

  const rich = (format: Format): void => {
    const region = document.createElement("div");
    const attributes: Record<string, string> = { class: "rich-text__text", role: "textbox", "aria-multiline": "true" };
    if (label) {
      label.id ||= `${textarea.id}-label`;
      attributes["aria-labelledby"] = label.id;
    } else attributes["aria-label"] = name;
    if (describedBy) attributes["aria-describedby"] = describedBy;
    if (required) attributes["aria-required"] = "true";
    if (textarea.getAttribute("aria-invalid")) attributes["aria-invalid"] = "true";
    const next = open(textarea.value, format, region, attributes);
    if (!next) return plain(strings.lost ?? "");
    const { editor } = next;
    const bar = toolbar(editor, toolsFor(format), format, name, strings);
    editor.setOptions({
      editorProps: {
        attributes,
        handleKeyDown: (_view, event) => {
          if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey || event.key.toLowerCase() !== "k") return false;
          if (!toolsFor(format).some((tool) => tool.id === "link")) return false;
          bar.openLink();
          return true;
        },
      },
    });
    editor.on("transaction", bar.refresh);
    editor.on("update", () => {
      textarea.value = shown = next.value();
      textarea.dispatchEvent(new Event("input", { bubbles: true }));
    });
    opened = next;
    shown = textarea.value;
    box = document.createElement("div");
    box.className = "rich-text";
    if (toolsFor(format).length) box.append(bar.element);
    box.append(region);
    textarea.before(box);
    textarea.hidden = true;
    // A browser will not send a form whose required field it cannot show; the
    // server asks for it.
    textarea.required = false;
    hint.textContent = "";
  };

  const start = (): void => {
    started = select?.value;
    plain("");
    const format = chosen();
    if (!format) return;
    // Without `p` the format would run the editor's paragraphs together.
    if (!keepsTag(format, "p")) return plain(strings.plain ?? "");
    try {
      rich(format);
    } catch (error) {
      console.error(error);
      plain("");
    }
  };
  start();

  select?.addEventListener("change", start);
  // Something else wrote to the field, such as the AI assistant.
  const follow = (): void => {
    if (opened && textarea.value !== shown) start();
  };
  textarea.addEventListener("input", follow);
  // Going back to a page restores its fields, the format too, with no event.
  window.addEventListener("pageshow", () => (select?.value === started ? follow() : start()));
  // What sends focus to the field (its label, the error summary) means the editor.
  label?.addEventListener("click", () => opened?.editor.view.focus());
  const focus = textarea.focus.bind(textarea);
  textarea.focus = (options) => (opened ? void opened.editor.view.focus() : focus(options));
}

function attachAll(root: ParentNode): void {
  root.querySelectorAll<HTMLTextAreaElement>(WIDGET).forEach((textarea) => {
    try {
      attach(textarea);
    } catch (error) {
      console.error(error);
    }
  });
}

attachAll(document);
// A value "Add another" puts on the page.
new MutationObserver((changes) => {
  for (const change of changes) {
    for (const node of change.addedNodes) if (node instanceof Element) attachAll(node.parentElement ?? node);
  }
}).observe(document.body, { childList: true, subtree: true });
