import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { PreviewBatcher, SupersededPreview } from "./preview";

/** A fetch that answers each batch with one result per component. */
function fakeFetch() {
  return vi.fn(async (_url: string, init: RequestInit) => {
    const body = JSON.parse(String(init.body)) as { components: Array<{ type: string; props: Record<string, unknown> }> };
    return new Response(
      JSON.stringify({
        results: body.components.map((c) => ({
          html: `<p>${c.type}:${JSON.stringify(c.props)}</p>`,
          stylesheets: ["/static/css/page-builder.css"],
          errors: [],
        })),
      }),
      { status: 200, headers: { "Content-Type": "application/json" } },
    );
  });
}

describe("the preview batcher", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("sends one request for an unchanged component", async () => {
    const fetch = fakeFetch();
    const batcher = new PreviewBatcher({ url: "/preview", fetchImpl: fetch as unknown as typeof globalThis.fetch });
    const component = { type: "TextBlock", props: { content: "## Hi" } };
    const first = batcher.request(component);
    await vi.advanceTimersByTimeAsync(300);
    expect((await first).html).toContain("TextBlock");
    // The same props again, as a new object: answered from the cache.
    const again = batcher.request({ type: "TextBlock", props: { content: "## Hi" } });
    await vi.advanceTimersByTimeAsync(300);
    expect((await again).html).toBe((await first).html);
    expect(batcher.cached({ type: "TextBlock", props: { content: "## Hi" } })?.html).toBe((await first).html);
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it("waits 300 ms, then sends everything that changed in one request", async () => {
    const fetch = fakeFetch();
    const batcher = new PreviewBatcher({ url: "/preview", fetchImpl: fetch as unknown as typeof globalThis.fetch });
    const a = batcher.request({ type: "Hero", props: { title: "A" } });
    await vi.advanceTimersByTimeAsync(200);
    const b = batcher.request({ type: "Cta", props: { heading: "B" } });
    await vi.advanceTimersByTimeAsync(200);
    expect(fetch).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(100);
    expect(fetch).toHaveBeenCalledTimes(1);
    const [url, init] = fetch.mock.calls[0];
    expect(url).toBe("/preview");
    expect(JSON.parse(String(init.body))).toEqual({
      components: [
        { type: "Hero", props: { title: "A" } },
        { type: "Cta", props: { heading: "B" } },
      ],
    });
    expect((await a).html).toContain("Hero");
    expect((await b).html).toContain("Cta");
  });

  it("asks again when the props change", async () => {
    const fetch = fakeFetch();
    const batcher = new PreviewBatcher({ url: "/preview", fetchImpl: fetch as unknown as typeof globalThis.fetch });
    const one = batcher.request({ type: "Hero", props: { title: "A" } });
    await vi.advanceTimersByTimeAsync(300);
    await one;
    const two = batcher.request({ type: "Hero", props: { title: "B" } });
    await vi.advanceTimersByTimeAsync(300);
    expect((await two).html).toContain('"B"');
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it("splits more than 50 changed components into batches of 50", async () => {
    const fetch = fakeFetch();
    const batcher = new PreviewBatcher({ url: "/preview", fetchImpl: fetch as unknown as typeof globalThis.fetch });
    const all = Array.from({ length: 51 }, (_, i) => batcher.request({ type: "TextBlock", props: { content: `n${i}` } }));
    await vi.advanceTimersByTimeAsync(300);
    const answers = await Promise.all(all);
    expect(answers[50].html).toContain("n50");
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(JSON.parse(String(fetch.mock.calls[0][1].body)).components).toHaveLength(50);
    expect(JSON.parse(String(fetch.mock.calls[1][1].body)).components).toHaveLength(1);
  });

  it("forgets a failed answer, so the next request asks again", async () => {
    const fetch = vi.fn(async () => new Response("no", { status: 500 }));
    const batcher = new PreviewBatcher({ url: "/preview", fetchImpl: fetch as unknown as typeof globalThis.fetch });
    const failed = batcher.request({ type: "Hero", props: {} });
    const settled = failed.catch((e: unknown) => e);
    await vi.advanceTimersByTimeAsync(300);
    expect(await settled).toBeInstanceOf(Error);
    const retry = batcher.request({ type: "Hero", props: {} }).catch((e: unknown) => e);
    await vi.advanceTimersByTimeAsync(300);
    await retry;
    expect(fetch).toHaveBeenCalledTimes(2);
  });
  it("sends only the latest draft of a component typed into without a pause", async () => {
    const fetch = fakeFetch();
    const batcher = new PreviewBatcher({ url: "/preview", fetchImpl: fetch as unknown as typeof globalThis.fetch });
    const drafts: Array<Promise<unknown>> = [];
    let text = "";
    for (let i = 0; i < 60; i++) {
      text += "x";
      const draft = batcher.request({ type: "TextBlock", props: { id: "TextBlock-1", content: text } });
      draft.catch(() => undefined);
      drafts.push(draft);
      await vi.advanceTimersByTimeAsync(100);
    }
    const other = batcher.request({ type: "Hero", props: { id: "Hero-1", title: "Kept" } });
    await vi.advanceTimersByTimeAsync(300);
    expect(fetch).toHaveBeenCalledTimes(1);
    const sent = JSON.parse(String(fetch.mock.calls[0][1].body)).components;
    expect(sent).toEqual([
      { type: "TextBlock", props: { id: "TextBlock-1", content: text } },
      { type: "Hero", props: { id: "Hero-1", title: "Kept" } },
    ]);
    await expect(drafts[0]).rejects.toBeInstanceOf(SupersededPreview);
    expect(((await drafts[59]) as { html: string }).html).toContain(text);
    expect((await other).html).toContain("Kept");
  });
});
