import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

// Dragging a component used to lose its grabbing cursor and text-selection
// suppression under the tightened `style-src` (BL-68): dnd-kit (bundled
// inside @measured/puck) shows both by inserting its own `<style>` block when
// a drag starts, which a policy without `'unsafe-inline'` blocks. Puck itself
// marks the dragging state with the `data-puck-dragging` attribute, not a
// style, so editor.css recreates the same effect as a permanent rule keyed
// off that attribute instead of relying on the blocked injection.
const css = readFileSync(resolve(__dirname, "editor.css"), "utf8");

describe("the drag cursor and selection-suppression rules", () => {
  it("key off Puck's own data-puck-dragging attribute, not an injected style", () => {
    // Descendants carry their own `cursor: grab`, which beats an inherited cursor.
    expect(css).toMatch(/\[data-puck-dragging\] \*[^{]*\{[^}]*cursor:\s*grabbing\s*!important/);
    expect(css).toMatch(/\[data-puck-dragging\][^{]*\{[^}]*user-select:\s*none\s*!important/);
  });
});

// The third block dnd-kit inserts places what is dragged. Blocked, a component
// dragged from the list stayed in the middle of the window and could not be
// dropped on the canvas (B651), so editor.css carries a copy of its rules.
describe("the rules that place what is dragged", () => {
  it("are the ones the bundled dnd-kit would insert", () => {
    const source = readFileSync(resolve(__dirname, "../node_modules/@dnd-kit/dom/index.js"), "utf8");
    const constant = (name: string) => {
      const value = source.match(new RegExp(`var ${name} = ["\`](.*?)["\`];`))?.[1];
      if (value === undefined) throw new Error(`@dnd-kit/dom no longer names ${name}`);
      return value.replace("${ATTR_PREFIX}", "data-dnd-");
    };
    const inserted = source
      .match(/var CSS_RULES = `([\s\S]*?)`/)?.[1]
      .replace(/\$\{(\w+)\}/g, (_, name: string) => constant(name));
    const plain = (text: string) => text.replace(/\/\*[\s\S]*?\*\//g, "").replace(/\s+/g, " ").trim();
    expect(inserted).toContain("--dnd-translate");
    expect(plain(css)).toContain(plain(inserted ?? ""));
  });
});
