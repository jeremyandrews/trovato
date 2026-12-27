// One mapping from a text format to the editor: each tool names the tags it
// needs, the schema it adds and what its button does. The document's schema
// and the toolbar are both read from it, so a button is never drawn for
// markup the format would strip, and nothing else can be pasted in.
import { Mark, Node, type ChainedCommands, type Editor, type Extensions } from "@tiptap/core";
import { Blockquote } from "@tiptap/extension-blockquote";
import { Bold } from "@tiptap/extension-bold";
import { Code } from "@tiptap/extension-code";
import { Document } from "@tiptap/extension-document";
import { HardBreak } from "@tiptap/extension-hard-break";
import { Heading } from "@tiptap/extension-heading";
import { HorizontalRule } from "@tiptap/extension-horizontal-rule";
import { Italic } from "@tiptap/extension-italic";
import { BulletList } from "@tiptap/extension-list/bullet-list";
import { ListItem } from "@tiptap/extension-list/item";
import { OrderedList } from "@tiptap/extension-list/ordered-list";
import { Paragraph } from "@tiptap/extension-paragraph";
import { Strike } from "@tiptap/extension-strike";
import { Text } from "@tiptap/extension-text";
import { UndoRedo } from "@tiptap/extensions/undo-redo";
import type { Node as DocumentNode } from "@tiptap/pm/model";
import { Plugin } from "@tiptap/pm/state";
import { keepsAttribute, keepsTag, type Format } from "./format";

export interface Tool {
  id: string;
  tags: string[];
  run?: (chain: ChainedCommands) => ChainedCommands;
  /** Whether the selection has it: a button with a state is a toggle. */
  active?: (editor: Editor) => boolean;
  shortcut?: string;
}

type Level = 2 | 3 | 4;
const LEVELS: Level[] = [2, 3, 4];

const TOOLS: Tool[] = [
  { id: "bold", tags: ["strong"], run: (c) => c.toggleMark("bold"), active: (e) => e.isActive("bold"), shortcut: "B" },
  { id: "italic", tags: ["em"], run: (c) => c.toggleMark("italic"), active: (e) => e.isActive("italic"), shortcut: "I" },
  { id: "strike", tags: ["s"], run: (c) => c.toggleMark("strike"), active: (e) => e.isActive("strike") },
  { id: "code", tags: ["code"], run: (c) => c.toggleMark("code"), active: (e) => e.isActive("code") },
  ...LEVELS.map((level) => ({
    id: `h${level}`,
    tags: [`h${level}`],
    run: (c: ChainedCommands) => c.toggleHeading({ level }),
    active: (e: Editor) => e.isActive("heading", { level }),
  })),
  { id: "ul", tags: ["ul", "li"], run: (c) => c.toggleBulletList(), active: (e) => e.isActive("bulletList") },
  { id: "ol", tags: ["ol", "li"], run: (c) => c.toggleOrderedList(), active: (e) => e.isActive("orderedList") },
  { id: "quote", tags: ["blockquote"], run: (c) => c.toggleBlockquote(), active: (e) => e.isActive("blockquote") },
  { id: "br", tags: ["br"], run: (c) => c.setHardBreak() },
  { id: "hr", tags: ["hr"], run: (c) => c.setHorizontalRule() },
  { id: "link", tags: ["a"], active: (e) => e.isActive("link"), shortcut: "K" },
];

/** The tools `format` keeps the markup of, in toolbar order. */
export function toolsFor(format: Format): Tool[] {
  return TOOLS.filter(
    (tool) =>
      tool.tags.every((tag) => keepsTag(format, tag)) &&
      (tool.id !== "link" || keepsAttribute(format, "a", "href", "https://example.com")),
  );
}

/** An attribute read from and written to the element, where the format keeps it. */
function kept(format: Format, name: string, tagOf: (attributes: Record<string, unknown>) => string) {
  return {
    [name]: {
      default: null,
      keepOnSplit: false,
      parseHTML: (element: HTMLElement) => {
        const value = element.getAttribute(name);
        return value !== null && keepsAttribute(format, element.localName, name, value) ? value : null;
      },
      renderHTML: (attributes: Record<string, unknown>) => {
        const value = attributes[name];
        return typeof value === "string" && keepsAttribute(format, tagOf(attributes), name, value) ? { [name]: value } : {};
      },
    },
  };
}

const link = (format: Format) =>
  Mark.create({
    name: "link",
    priority: 1000,
    inclusive: false,
    addAttributes: () => ({
      ...kept(format, "href", () => "a"),
      ...kept(format, "target", () => "a"),
      ...kept(format, "title", () => "a"),
    }),
    parseHTML: () => [
      {
        tag: "a[href]",
        getAttrs: (element) => keepsAttribute(format, "a", "href", element.getAttribute("href") ?? "") && null,
      },
    ],
    renderHTML: ({ HTMLAttributes }) => ["a", HTMLAttributes, 0],
  });

/** Where a heading repeats the id of one before it. */
function repeatedIds(doc: DocumentNode): number[] {
  const seen = new Set<unknown>();
  const at: number[] = [];
  doc.descendants((node, pos) => {
    if (!node.attrs.id) return;
    if (seen.has(node.attrs.id)) at.push(pos);
    seen.add(node.attrs.id);
  });
  return at;
}

const definitionList = [
  Node.create({
    name: "definitionList",
    group: "block",
    content: "(definitionTerm|definition)+",
    parseHTML: () => [{ tag: "dl" }],
    renderHTML: () => ["dl", 0],
  }),
  Node.create({
    name: "definitionTerm",
    content: "inline*",
    defining: true,
    parseHTML: () => [{ tag: "dt" }],
    renderHTML: () => ["dt", 0],
  }),
  Node.create({
    name: "definition",
    content: "block+",
    defining: true,
    parseHTML: () => [{ tag: "dd" }],
    renderHTML: () => ["dd", 0],
  }),
];

/** The document schema `format` allows, with undo. */
export function extensionsFor(format: Format): Extensions {
  const has = new Set(toolsFor(format).map((tool) => tool.id));
  const levels = LEVELS.filter((level) => has.has(`h${level}`));
  const extensions: Extensions = [Document, Paragraph, Text, UndoRedo];
  if (has.has("bold")) extensions.push(Bold);
  if (has.has("italic")) extensions.push(Italic);
  if (has.has("strike")) extensions.push(Strike);
  // Tiptap's code mark shuts out every other; a linked `code` is ordinary.
  if (has.has("code")) extensions.push(Code.extend({ excludes: "" }));
  if (levels.length) {
    extensions.push(
      Heading.extend({
        addAttributes() {
          return { ...this.parent?.(), ...kept(format, "id", ({ level }) => `h${level}`) };
        },
        // An id is never made up: splitting or copying a heading copies its id
        // too, and only the first keeps it.
        addProseMirrorPlugins: () => [
          new Plugin({
            appendTransaction: (_transactions, old, state) => {
              const repeated = repeatedIds(state.doc);
              if (repeated.length <= repeatedIds(old.doc).length) return null;
              return repeated.reduce((tr, pos) => tr.setNodeAttribute(pos, "id", null), state.tr);
            },
          }),
        ],
      }).configure({ levels }),
    );
  }
  if (has.has("ul")) extensions.push(BulletList);
  if (has.has("ol")) {
    extensions.push(
      OrderedList.extend({
        addAttributes: () => ({
          ...kept(format, "type", () => "ol"),
          start: {
            default: 1,
            parseHTML: (element: HTMLElement) => (keepsAttribute(format, "ol", "start", "") && Number.parseInt(element.getAttribute("start") ?? "", 10)) || 1,
            renderHTML: ({ start }) => (start !== 1 && keepsAttribute(format, "ol", "start", "") ? { start } : {}),
          },
        }),
      }),
    );
  }
  if (has.has("ul") || has.has("ol")) {
    // Tab moves on to the next control, as everywhere else on the form.
    extensions.push(
      ListItem.extend({
        addKeyboardShortcuts() {
          return { Enter: () => this.editor.commands.splitListItem(this.name) };
        },
      }),
    );
  }
  if (has.has("quote")) extensions.push(Blockquote);
  if (has.has("br")) extensions.push(HardBreak);
  if (has.has("hr")) extensions.push(HorizontalRule);
  if (has.has("link")) extensions.push(link(format));
  if (["dl", "dt", "dd"].every((tag) => keepsTag(format, tag))) extensions.push(...definitionList);
  return extensions;
}
