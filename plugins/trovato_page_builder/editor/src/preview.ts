/**
 * The canvas's previews: every component on the canvas is drawn by the
 * kernel, through `POST /api/v1/page-builder/preview`, exactly as the page
 * will draw it.
 *
 * A `PreviewBatcher` waits 300 ms after the last change, then sends one
 * request holding every component whose props changed (at most 50 a
 * request, the endpoint's limit), each in its latest draft only, and keeps
 * each answer by the JSON of the component's type, props and zone names, so
 * a component that did not change is never asked for again.
 */

/** The kernel's rendering of one component, and its validation errors. */
export type Preview = {
  html: string;
  stylesheets: string[];
  errors: Array<{ field: string; message: string }>;
};

/**
 * One component as the preview endpoint takes it. `zones` names the drop
 * zones the canvas shows, each empty: the kernel draws one slot per zone for
 * the canvas to mount its drop zone in.
 */
export type PreviewComponent = {
  type: string;
  props: Record<string, unknown>;
  zones?: Record<string, never[]>;
};

/** The most components one preview request carries (the endpoint's limit). */
export const MAX_BATCH = 50;

/** How long the canvas waits after a change before it asks. */
export const PREVIEW_DELAY_MS = 300;

/** The answers kept: enough for a long page and its recent edits. */
const MAX_CACHED = 500;

type Pending = {
  key: string;
  component: PreviewComponent;
  resolve: (p: Preview) => void;
  reject: (e: unknown) => void;
};

/** Why a request was dropped: a newer draft of its component replaced it. */
export class SupersededPreview extends Error {
  constructor() {
    super("replaced by a newer draft of the same component");
    this.name = "SupersededPreview";
  }
}

/** The component's own id on the canvas (Puck's `props.id`), if it has one. */
function componentId(component: PreviewComponent): string | undefined {
  const id = component.props.id;
  return typeof id === "string" && id !== "" ? id : undefined;
}

/** What a cached answer is kept by. */
export function previewKey(component: PreviewComponent): string {
  return JSON.stringify([component.type, component.props, Object.keys(component.zones ?? {})]);
}

export class PreviewBatcher {
  private readonly url: string;
  private readonly delayMs: number;
  private readonly fetchImpl: typeof fetch;
  private readonly asked = new Map<string, Promise<Preview>>();
  private readonly answers = new Map<string, Preview>();
  private pending: Pending[] = [];
  private timer: ReturnType<typeof setTimeout> | undefined;

  constructor(opts: { url: string; delayMs?: number; fetchImpl?: typeof fetch }) {
    this.url = opts.url;
    this.delayMs = opts.delayMs ?? PREVIEW_DELAY_MS;
    // Called unbound: `window.fetch` refuses to run as another object's method.
    const own = opts.fetchImpl;
    this.fetchImpl = own ?? ((input, init) => fetch(input, init));
  }

  /** The answer already received for `component`, if any. */
  cached(component: PreviewComponent): Preview | undefined {
    return this.answers.get(previewKey(component));
  }

  /** The kernel's rendering of `component`: from the cache, or in the next batch. */
  request(component: PreviewComponent): Promise<Preview> {
    const key = previewKey(component);
    const known = this.asked.get(key);
    if (known) return known;
    // A newer draft of a component still waiting replaces the older one:
    // typing sends only what the field holds when the typing pauses.
    const id = componentId(component);
    if (id !== undefined) {
      this.pending = this.pending.filter((p) => {
        if (componentId(p.component) !== id) return true;
        this.asked.delete(p.key);
        p.reject(new SupersededPreview());
        return false;
      });
    }
    const promise = new Promise<Preview>((resolve, reject) => {
      this.pending.push({ key, component, resolve, reject });
    });
    this.asked.set(key, promise);
    if (this.timer !== undefined) clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      this.timer = undefined;
      void this.flush();
    }, this.delayMs);
    return promise;
  }

  private async flush(): Promise<void> {
    const batch = this.pending;
    this.pending = [];
    for (let i = 0; i < batch.length; i += MAX_BATCH) {
      void this.send(batch.slice(i, i + MAX_BATCH));
    }
  }

  private async send(chunk: Pending[]): Promise<void> {
    try {
      const response = await this.fetchImpl(this.url, {
        method: "POST",
        credentials: "same-origin",
        // No CSRF token: the endpoint changes nothing, and tokens are single
        // use, so sending the page's would spend the one the form posts.
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ components: chunk.map((p) => p.component) }),
      });
      if (!response.ok) throw new Error(`preview failed: ${response.status}`);
      const body = (await response.json()) as { results?: Preview[] };
      chunk.forEach((p, i) => {
        const result = body.results?.[i];
        if (!result) {
          this.asked.delete(p.key);
          p.reject(new Error("preview missing from the answer"));
          return;
        }
        this.remember(p.key, result);
        p.resolve(result);
      });
    } catch (e) {
      for (const p of chunk) {
        // Forgotten, so the next request for it asks again.
        this.asked.delete(p.key);
        p.reject(e);
      }
    }
  }

  private remember(key: string, preview: Preview): void {
    this.answers.set(key, preview);
    while (this.answers.size > MAX_CACHED) {
      const oldest = this.answers.keys().next().value as string;
      this.answers.delete(oldest);
      this.asked.delete(oldest);
    }
  }
}
