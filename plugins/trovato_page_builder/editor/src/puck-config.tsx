/**
 * Puck editor configuration for Trovato Page Builder, built from the kernel's
 * component registry.
 *
 * `buildConfig` reads the registry `/api/v1/page-builder/components` serves
 * and makes one Puck component per entry the editor offers: its label,
 * category, fields (see `fields.tsx`) and default props all come from the
 * component's `.component.toml`, so a plugin's components appear here with
 * no editor change.
 *
 * Rendering in the canvas: every component, the standard set's and every
 * plugin's alike, is drawn by the kernel itself through
 * `/api/v1/page-builder/preview` (`ServerPreview`), so the canvas shows
 * exactly what the page will: the component's template, the kernel's
 * normalization and sanitizer, and in place of a component that cannot be
 * drawn, the placeholder the page shows an editor. There is no React copy of
 * any template. A component's drop zones are Puck's, mounted in the empty
 * slots the kernel draws where the zone's children go. A live component
 * (`live` in its entry) is drawn by its plugin's code, which the preview calls
 * as the page does, with the controls of its form switched off.
 *
 * Convention: component type names use PascalCase ("CardGrid", "Cta").
 * All-caps acronyms like "CTA" become "Cta" for clean kebab-case conversion.
 */

import type { Config } from "@measured/puck";
import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";

import { SHEETS_ATTR } from "./canvas";
import { tr } from "./i18n";
import { defaultProps, puckFields, type EditorContext } from "./fields";
import { PreviewBatcher, previewKey, SupersededPreview, type Preview, type PreviewComponent } from "./preview";
import type { ComponentDefinition, FieldDefinition } from "./registry";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function zoneCount(layout: string): number {
  return (layout || "1/2+1/2").split("+").length;
}

/** The registry, by type name, for `variantClass`. Set by `buildConfig`. */
let registryIndex = new Map<string, ComponentDefinition>();

/**
 * The class a select field's chosen option adds, if the component declares
 * it: the same rule the kernel applies to `variant_classes`.
 */
export function variantClass(type: string, field: string, value: unknown): string {
  const def = registryIndex.get(type);
  const f = def?.fields.find((x) => x.name === field);
  if (!def || !f || f.type !== "select" || typeof value !== "string") return "";
  const cls = f.options.find((o) => o.value === value)?.class;
  return cls && def.classes.includes(cls) ? cls : "";
}

/**
 * The drop zones the canvas shows for a component: its declared zones, and
 * for Columns only as many as its layout has columns.
 */
export function zonesOf(def: ComponentDefinition, props: Record<string, unknown>): string[] {
  if (!def.has_zones) return [];
  if (def.type_name === "Columns") {
    const count = zoneCount(typeof props.layout === "string" ? props.layout : "");
    return def.zone_names.slice(0, count);
  }
  return def.zone_names;
}

/**
 * What a visitor could operate inside a component: on the canvas the whole
 * component is the thing selected, so these are made inert (not focusable,
 * not clickable), except inside a zone slot, where each child component
 * quiets its own.
 */
const INTERACTIVE =
  "a[href], area[href], button, input, select, textarea, iframe, summary, audio[controls], video[controls], [tabindex], [contenteditable]";

function quiet(container: HTMLElement): void {
  container.querySelectorAll<HTMLElement>(INTERACTIVE).forEach((el) => {
    const slot = el.closest(".pb-zone-slot");
    if (slot && container.contains(slot)) return;
    el.setAttribute("inert", "");
  });
}

// ---------------------------------------------------------------------------
// Every component: the kernel's own rendering
// ---------------------------------------------------------------------------

export function ServerPreview(props: {
  def: ComponentDefinition;
  componentProps: Record<string, unknown>;
  batcher: PreviewBatcher;
  zones: string[];
  renderDropZone?: (opts: { zone: string }) => React.ReactNode;
}) {
  const { def, componentProps, batcher, zones, renderDropZone } = props;
  const component: PreviewComponent = {
    type: def.type_name,
    props: componentProps,
    ...(zones.length > 0 ? { zones: Object.fromEntries(zones.map((z) => [z, [] as never[]])) } : {}),
  };
  const key = previewKey(component);
  const [preview, setPreview] = useState<Preview | undefined>(() => batcher.cached(component));
  const [failed, setFailed] = useState(false);
  const [slots, setSlots] = useState<Record<string, HTMLElement>>({});
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let live = true;
    const known = batcher.cached(component);
    if (known) setPreview(known);
    batcher
      .request(component)
      .then((p) => {
        if (!live) return;
        setPreview(p);
        setFailed(false);
      })
      .catch((e) => {
        // A newer draft is on its way: not a failure.
        if (live && !(e instanceof SupersededPreview)) setFailed(true);
      });
    return () => {
      live = false;
    };
    // `key` stands for the component's content.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, batcher]);

  const html = preview?.html ?? "";
  // One object per HTML string: React sets the HTML again whenever this
  // object changes, which would undo `quiet` and take the zone slots (and
  // the drop zones mounted in them) away on every render.
  const inner = useMemo(() => ({ __html: html }), [html]);
  const zoneList = zones.join(" ");
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    quiet(el);
    const found: Record<string, HTMLElement> = {};
    for (const zone of zones) {
      const slot = el.querySelector<HTMLElement>(`.pb-zone-slot--${CSS.escape(zone)}`);
      if (slot) found[zone] = slot;
    }
    setSlots(found);
    // `html` and `zoneList` stand for what is drawn.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [html, zoneList]);

  // A component the kernel could not draw is its placeholder alone, as on
  // the page, which draws none of its zones' children either.
  const isPlaceholder = /^\s*<div class="pb-render-error"/.test(html);
  // A live component may draw nothing for now (no upcoming event, say), and
  // what cannot be seen cannot be selected.
  const isQuiet = def.live === true && preview !== undefined && html.trim() === "";
  const sheets = useMemo(() => JSON.stringify(preview?.stylesheets ?? []), [preview]);

  return (
    // The frame links the sheets each preview carries (canvas.ts).
    <div className="pb-server-preview" data-component={def.type_name} {...{ [SHEETS_ATTR]: sheets }}>
      {failed ? <p className="pb-server-preview__note">{tr("Preview unavailable.")}</p> : null}
      {isQuiet ? <p className="pb-server-preview__note">{tr("This block shows nothing right now.")}</p> : null}
      {preview && preview.errors.length > 0 ? (
        <ul className="pb-server-preview__errors" role="alert">
          {preview.errors.map((e, i) => (
            <li key={i}>
              {e.field ? tr("{field}: {message}", { field: e.field, message: e.message }) : e.message}
            </li>
          ))}
        </ul>
      ) : null}
      {/* The kernel's sanitized rendering of this component. */}
      <div ref={ref} className="pb-server-preview__html" dangerouslySetInnerHTML={inner} />
      {renderDropZone && !isPlaceholder
        ? zones.map((zone) =>
            slots[zone] ? (
              <React.Fragment key={zone}>{createPortal(renderDropZone({ zone }), slots[zone])}</React.Fragment>
            ) : (
              // Until the kernel's slot for it is drawn (or if the template
              // draws none), the zone sits below the component.
              <div key={zone} className="pb-server-preview__zone">
                {renderDropZone({ zone })}
              </div>
            ),
          )
        : null}
    </div>
  );
}

// ---------------------------------------------------------------------------
// The config
// ---------------------------------------------------------------------------

/**
 * The page settings form (Puck's root fields): the built in title, then every
 * page root field the enabled plugins declare, with the same field mapping
 * components use, each starting at its declared default.
 */
export function rootConfig(rootFields: FieldDefinition[], ctx: EditorContext): NonNullable<Config<any>["root"]> {
  return {
    fields: {
      title: { type: "text", label: tr("Title") },
      ...puckFields(rootFields, ctx, false),
    },
    defaultProps: { title: "", ...defaultProps(rootFields) },
    // The wrappers an item page draws its page builder field in (base.html,
    // the item template), so the site's sheets lay the canvas out as they
    // lay out the page. Divs, not landmarks: the canvas is not a page.
    render: ({ children }: { children?: React.ReactNode }) => (
      <div className="main">
        <div className="container">
          <div className="item">
            <div className="item__content">
              <div className="field field--page-builder">{children}</div>
            </div>
          </div>
        </div>
      </div>
    ),
  };
}

/**
 * Build the Puck config from the registry. Components with `in_editor =
 * false` stay out of the picker (a stored page holding one still loads).
 * Categories appear in registry order: the standard set's first, then each
 * plugin's. `rootFields` are the page settings form's fields after the title.
 */
export function buildConfig(
  registry: ComponentDefinition[],
  ctx: EditorContext,
  rootFields: FieldDefinition[] = [],
): Config<any> {
  registryIndex = new Map(registry.map((d) => [d.type_name, d]));
  const batcher = ctx.batcher ?? new PreviewBatcher({ url: ctx.previewUrl });
  const components: Config<any>["components"] = {};
  const categories: Record<string, { components: string[]; visible?: boolean; title?: string }> = {};
  const hidden: string[] = [];

  for (const def of registry) {
    const isKernel = def.source.kind === "kernel";
    components[def.type_name] = {
      label: def.label,
      fields: puckFields(def.fields, ctx, isKernel),
      defaultProps: defaultProps(def.fields),
      // Props are whatever the registry's fields hold, so they are not typed here.
      // eslint-disable-next-line @typescript-eslint/no-explicit-any
      render: (renderProps: any) => {
        const { puck, id: _id, editMode: _edit, ...componentProps } = renderProps;
        return (
          <ServerPreview
            def={def}
            componentProps={componentProps}
            batcher={batcher}
            zones={zonesOf(def, componentProps)}
            renderDropZone={def.has_zones ? puck?.renderDropZone : undefined}
          />
        );
      },
    };
    if (!def.in_editor) {
      hidden.push(def.type_name);
      continue;
    }
    (categories[def.category] ??= { components: [] }).components.push(def.type_name);
  }
  // Loadable from a stored page, never offered in the picker.
  if (hidden.length > 0) categories.not_offered = { components: hidden, visible: false };

  return { categories, components, root: rootConfig(rootFields, ctx) };
}
