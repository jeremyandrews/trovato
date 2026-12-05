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
