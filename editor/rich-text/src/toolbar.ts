// The toolbar (WAI-ARIA toolbar pattern: one tab stop, arrow keys, Home and
// End) and the link dialog. Every word comes from the server, translated.
import type { Editor } from "@tiptap/core";
import { keepsAttribute, scheme, type Format } from "./format";
import type { Tool } from "./schema";

export type Strings = Record<string, string>;

/** The schemes the server's filter keeps in a link (ammonia's own list). */
const SCHEMES =
  "bitcoin ftp ftps geo http https im irc ircs magnet mailto mms mx news nntp openpgp4fpr sip sms smsto ssh tel url webcal wtai xmpp".split(" ");

/** Whether a link to `address` survives the server's filter. */
export function linkable(address: string): boolean {
  const named = /^([a-z][a-z0-9+.-]*):/.exec(scheme(address));
  return !named || SCHEMES.includes(named[1]!);
}

function make<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attributes: Record<string, string> = {},
  ...children: (Node | string)[]
): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
  element.append(...children);
  return element;
}

export interface Toolbar {
  element: HTMLElement;
  /** Show which tools the selection has. */
  refresh: () => void;
  openLink: () => void;
}

export function toolbar(editor: Editor, tools: Tool[], format: Format, label: string, strings: Strings): Toolbar {
  const word = (key: string): string => strings[key] ?? key;
  const element = make("div", {
    class: "rich-text__toolbar",
    role: "toolbar",
    "aria-label": word("toolbar").replace("{label}", label),
  });
  const openLink = (): void => linkDialog(editor, format, word);
  const buttons = tools.map((tool) => {
    const button = make("button", { type: "button", class: "rich-text__button", tabindex: "-1" }, word(tool.id));
    if (tool.shortcut) button.setAttribute("aria-keyshortcuts", `Control+${tool.shortcut} Meta+${tool.shortcut}`);
    // The selection stays where it is while the mouse presses a button.
    button.addEventListener("mousedown", (event) => event.preventDefault());
    button.addEventListener("click", () => {
      // Not Tiptap's `focus`, which waits a frame: keys pressed at once after
      // the button would press it again.
      editor.view.focus();
      if (tool.run) tool.run(editor.chain()).run();
      else openLink();
    });
    return button;
  });
  element.append(...buttons);
  const current = (at: number): void => buttons.forEach((b, i) => b.setAttribute("tabindex", i === at ? "0" : "-1"));
  current(0);
  element.addEventListener("focusin", (event) => current(buttons.indexOf(event.target as HTMLButtonElement)));
  element.addEventListener("keydown", (event) => {
    const at = buttons.indexOf(event.target as HTMLButtonElement);
    const step = getComputedStyle(element).direction === "rtl" ? -1 : 1;
    const to = { ArrowRight: at + step, ArrowLeft: at - step, Home: 0, End: buttons.length - 1 }[event.key];
    if (to === undefined) return;
    event.preventDefault();
    buttons[(to + buttons.length) % buttons.length]?.focus();
  });
  const refresh = (): void =>
    tools.forEach((tool, i) => {
      if (tool.active) buttons[i]!.setAttribute("aria-pressed", String(tool.active(editor)));
    });
  refresh();
  return { element, refresh, openLink };
}

let dialogs = 0;

/** Ask for a link's address, and put it on the selection. On the page's
 * `body`, so its fields are never part of the form being edited. */
function linkDialog(editor: Editor, format: Format, word: (key: string) => string): void {
  const id = `rich-text-link-${++dialogs}`;
  const on = editor.isActive("link");
  const { href, target, title } = editor.getAttributes("link") as Record<string, string | null>;
  const address = make("input", { id, type: "text", class: "form-text", inputmode: "url", autocomplete: "off", spellcheck: "false" });
  address.value = href ?? "";
  const problem = make("p", { id: `${id}-error`, class: "form-item__error", role: "alert" });
  const newTab = make("input", { id: `${id}-tab`, type: "checkbox", class: "form-checkbox" });
  newTab.checked = target === "_blank";
  const cancel = make("button", { type: "button", class: "button button--secondary" }, word("cancel"));
  const actions = make(
    "div",
    { class: "rich-text-link__actions" },
    make("button", { type: "submit", class: "button button--primary" }, word("save_link")),
    cancel,
  );
  const form = make(
    "form",
    { method: "dialog", novalidate: "" },
    make("h2", { id: `${id}-title`, class: "rich-text-link__title" }, word("link")),
    make("div", { class: "form-item" }, make("label", { class: "form-item__label", for: id }, word("address")), problem, address),
  );
  if (keepsAttribute(format, "a", "target", "_blank")) {
    form.append(
      make("div", { class: "form-item form-checkbox-wrapper" }, newTab, make("label", { for: newTab.id }, word("new_tab"))),
    );
  }
  form.append(actions);
  const dialog = make("dialog", { class: "rich-text-link", "aria-labelledby": `${id}-title` }, form);
  const finish = (change?: () => void): void => {
    dialog.close();
    editor.view.focus();
    change?.();
  };
  cancel.addEventListener("click", () => finish());
  if (on) {
    const remove = make("button", { type: "button", class: "button button--secondary" }, word("remove_link"));
    remove.addEventListener("click", () =>
      finish(() => editor.chain().extendMarkRange("link").unsetMark("link").run()),
    );
    actions.append(remove);
  }
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const to = address.value.trim();
    if (!to || !linkable(to)) {
      problem.textContent = word(to ? "bad_address" : "no_address");
      address.setAttribute("aria-invalid", "true");
      address.setAttribute("aria-describedby", problem.id);
      address.focus();
      return;
    }
    // A target the dialog does not offer stays as it was.
    const attributes = { href: to, target: newTab.checked ? "_blank" : target === "_blank" ? null : (target ?? null), title: title ?? null };
    finish(() => {
      const chain = editor.chain();
      if (on) chain.extendMarkRange("link").setMark("link", attributes).run();
      else if (editor.state.selection.empty) {
        chain.insertContent({ type: "text", text: to, marks: [{ type: "link", attrs: attributes }] }).run();
      } else chain.setMark("link", attributes).run();
    });
  });
  dialog.addEventListener("close", () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
}
