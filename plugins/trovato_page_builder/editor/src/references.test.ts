import { describe, expect, it } from "vitest";

import { parseChoices } from "./data";
import { gatherArgs, gatherId, gatherValue, puckField } from "./fields";
import type { FieldDefinition } from "./registry";

describe("a gather reference's value", () => {
  it("stays the plain id with no argument, as pages stored before arguments", () => {
    expect(gatherValue("recent", {})).toBe("recent");
    expect(gatherValue("recent", { topic: "" })).toBe("recent");
    expect(gatherValue("recent", { topic: { from: "item." } })).toBe("recent");
  });

  it("carries its arguments, fixed and from the page's field", () => {
    expect(gatherValue("recent", { topic: "rust", tag: { from: "item.field_tag" } })).toEqual({
      id: "recent",
      args: { topic: "rust", tag: { from: "item.field_tag" } },
    });
  });

  it("is read back from either shape", () => {
    expect(gatherId("recent")).toBe("recent");
    expect(gatherId({ id: "recent", args: { topic: "rust" } })).toBe("recent");
    expect(gatherId(undefined)).toBe("");
    expect(gatherArgs("recent")).toEqual({});
    expect(gatherArgs({ id: "recent", args: { topic: "rust" } })).toEqual({ topic: "rust" });
  });
});

describe("the widget's field list", () => {
  it("reads labelled choices and drops anything else", () => {
    expect(parseChoices('[{"value":"field_tag","label":"Tag"},{"value":3}]')).toEqual([
      { value: "field_tag", label: "Tag" },
    ]);
    expect(parseChoices("not json")).toEqual([]);
    expect(parseChoices(undefined)).toEqual([]);
  });
});

describe("a lens field", () => {
  it("is a select of the lenses the kernel offers, by their labels", () => {
    const field = { name: "lens", type: "lens", required: false, hidden: false, label: "Show as" } as FieldDefinition;
    const ctx = {
      previewUrl: "/preview",
      lenses: [
        { value: "card", label: "Card" },
        { value: "summary", label: "Summary" },
      ],
    };
    expect(puckField(field, ctx)).toEqual({
      type: "select",
      label: "Show as",
      options: [
        { label: "Card", value: "card" },
        { label: "Summary", value: "summary" },
      ],
    });
  });
});
