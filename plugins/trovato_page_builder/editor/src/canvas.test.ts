import { describe, expect, it } from "vitest";

import { isSameOrigin, linksToKeep, pageOrderSheets, parseCanvasStylesheets } from "./canvas";

/** A preview element: what it holds, and its sheets. */
class Node {
  constructor(
    readonly name: string,
    readonly sheets: string[],
    readonly children: Node[] = [],
  ) {}
  contains(other: Node): boolean {
    return other === this || this.children.some((c) => c.contains(other));
  }
}

/** The previews in document order, as `querySelectorAll` lists them. */
function documentOrder(nodes: Node[]): Node[] {
  return nodes.flatMap((n) => [n, ...documentOrder(n.children)]);
}

const sheetsOf = (n: Node) => n.sheets;
const BASE = "https://site.example/admin/content/1/edit";

describe("the canvas sheets", () => {
  it("links each component's sheets after those of the components in its zones, in page order", () => {
    const child = new Node("child", ["/c.css"]);
    const section = new Node("section", ["/s.css"], [child]);
    const after = new Node("after", ["/a.css", "/c.css"]);
    expect(pageOrderSheets(documentOrder([section, after]), sheetsOf)).toEqual(["/c.css", "/s.css", "/a.css"]);
  });

  it("follows the components: a moved one moves its sheet, a removed one takes it away", () => {
    const red = new Node("red", ["/red.css"]);
    const blue = new Node("blue", ["/blue.css"]);
    const before = pageOrderSheets(documentOrder([red, blue]), sheetsOf);
    expect(before).toEqual(["/red.css", "/blue.css"]);
    const moved = pageOrderSheets(documentOrder([blue, red]), sheetsOf);
    expect(linksToKeep(before, ["/base.css", ...moved])).toEqual(["/base.css", "/blue.css", "/red.css"]);
    const removed = pageOrderSheets(documentOrder([blue]), sheetsOf);
    expect(linksToKeep(["/base.css", ...moved], ["/base.css", ...removed])).toEqual(["/base.css", "/blue.css"]);
  });

  it("leaves a frame whose links already match alone", () => {
    expect(linksToKeep(["/base.css", "/a.css"], ["/base.css", "/a.css", "/a.css"])).toBeNull();
  });

  it("links only sheets the browser would fetch from this site", () => {
    expect(isSameOrigin("/static/css/base.css?v=1", BASE)).toBe(true);
    for (const href of ["//evil.example/x.css", "/\\evil.example/x.css", "https://evil.example/x.css", "x.css"]) {
      expect(isSameOrigin(href, BASE)).toBe(false);
    }
    expect(parseCanvasStylesheets(JSON.stringify(["/ok.css", "/\\evil.example/x.css"]), BASE)).toEqual(["/ok.css"]);
  });
});
