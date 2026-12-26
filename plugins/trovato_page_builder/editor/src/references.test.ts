import { describe, expect, it, vi } from "vitest";

import { parseChoices } from "./data";
import { gatherArgs, gatherChoice, gatherId, gatherValue, puckField, startItemSearch, withChoice } from "./fields";
import type { Found } from "./fields";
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

describe("an item search", () => {
  /** A finder whose answers the test releases, one per search, in any order. */
  function deferredFinder() {
    const pending: Array<{ type: string; query: string; answer: (found: Found[]) => void }> = [];
    const find = (type: string, query: string) =>
      new Promise<Found[]>((answer) => pending.push({ type, query, answer }));
    return { find, pending };
  }

  it("keeps the newest search's answer when an earlier one arrives late", async () => {
    vi.useFakeTimers();
    const { find, pending } = deferredFinder();
    let shown: Found[] = [];
    const set = (found: Found[]) => {
      shown = found;
    };
    // A search of posts, then the content type changes to pages.
    const cancelPosts = startItemSearch("post", "ru", set, find, 0);
    vi.runAllTimers();
    cancelPosts();
    startItemSearch("page", "ru", set, find, 0);
    vi.runAllTimers();
    expect(pending.map((p) => p.type)).toEqual(["post", "page"]);
    pending[1].answer([{ id: "p1", title: "A page" }]);
    await Promise.resolve();
    pending[0].answer([{ id: "x1", title: "A post" }]);
    await Promise.resolve();
    expect(shown).toEqual([{ id: "p1", title: "A page" }]);
    vi.useRealTimers();
  });

  it("clears the results when the query is too short to search", () => {
    let shown: Found[] = [{ id: "x1", title: "A post" }];
    const find = vi.fn();
    startItemSearch("post", "r", (found) => (shown = found), find, 0);
    expect(shown).toEqual([]);
    expect(find).not.toHaveBeenCalled();
  });
});

describe("the gather choices", () => {
  it("add a gather read on its own once, with its arguments", () => {
    const listed = [gatherChoice({ query_id: "recent", label: "Recent" })];
    const found = gatherChoice({ query_id: "by_tag", label: "By tag", arguments: ["tag"] });
    expect(withChoice(listed, found)).toEqual([
      { id: "recent", title: "Recent", arguments: [] },
      { id: "by_tag", title: "By tag", arguments: ["tag"] },
    ]);
    expect(withChoice(withChoice(listed, found), found)).toHaveLength(2);
    expect(withChoice(listed, null)).toBe(listed);
  });
});
