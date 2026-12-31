/**
 * Mount the page builder on every `[data-page-builder]` widget a form holds.
 *
 * The widget (templates/form/widget--page_builder.html) carries a hidden
 * input with the stored page JSON, the URL of the component registry and
 * the stylesheets the item's public page links (`data-canvas-stylesheets`).
 * The editor reads the registry, builds its config from it, opens the stored
 * page, and writes the page back into the hidden input on every change, so
 * the form's own Save button saves it and the kernel validates it.
 *
 * The canvas is a frame styled as the public page is (see `canvas.ts`), and
 * every component in it is drawn by the kernel (see `puck-config.tsx`).
 */

import { createUsePuck, Puck } from "@measured/puck";
import "@measured/puck/no-external.css";
import React, { useEffect, useRef } from "react";
import { createRoot } from "react-dom/client";

import { keepCanvasStyles, parseCanvasStylesheets } from "./canvas";
import { parseChoices, parseStored, puckToStored, storedToPuck, type PuckData } from "./data";
import type { EditorContext } from "./fields";
import { tr } from "./i18n";
import { PreviewBatcher } from "./preview";
import { buildConfig } from "./puck-config";
import { patchPuckMarkup } from "./puck-a11y";
import type { Choice, ComponentDefinition, RegistryResponse, RootFieldDefinition } from "./registry";
import "./editor.css";

/** The canvas frame: kept styled by the public page's sheets. */
function CanvasFrame(props: { children: React.ReactNode; document?: Document; sheets: string[] }) {
  const { children, document: frame, sheets } = props;
  useEffect(() => (frame ? keepCanvasStyles(frame, sheets) : undefined), [frame, sheets]);
  return <>{children}</>;
}

/** The zone Puck keeps the page's top level components in. */
const ROOT_ZONE = "root:default-zone";

const usePuckStore = createUsePuck();

/**
 * A drawer item that Enter or Space adds to the page. Puck makes each drawer
 * item a focusable button but inserts a component only by dragging it with a
 * pointer; here the key puts the component at the end of the page and
 * selects it, its fields then next in the tab order.
 */
function DrawerItem(props: { children: React.ReactNode; name: string }) {
  const { children, name } = props;
  const dispatch = usePuckStore((s) => s.dispatch);
  const count = usePuckStore((s) => s.appState.data.content.length);
  const ref = useRef<HTMLDivElement>(null);
  const insert = useRef<() => void>(() => undefined);
  insert.current = () => {
    dispatch({ type: "insert", componentType: name, destinationIndex: count, destinationZone: ROOT_ZONE });
    dispatch({ type: "setUi", ui: { itemSelector: { index: count, zone: ROOT_ZONE } } });
  };
  useEffect(() => {
    const item = ref.current?.closest<HTMLElement>("[data-puck-drawer-item]");
    if (!item) return undefined;
    const onKey = (e: KeyboardEvent) => {
      // Only the draggable copy is a button; Puck draws a still one behind it.
      if (item.getAttribute("role") !== "button" || e.target !== item) return;
      if (e.key !== "Enter" && e.key !== " ") return;
      e.preventDefault();
      insert.current();
    };
    item.addEventListener("keydown", onKey);
    return () => item.removeEventListener("keydown", onKey);
  }, []);
  return (
    <div ref={ref} className="pb-drawer-item">
      {children}
    </div>
  );
}

async function mount(host: HTMLElement): Promise<void> {
  const inputId = host.dataset.pageBuilderInput ?? "";
  const input = document.getElementById(inputId) as HTMLInputElement | null;
  if (!input) return;
  const registryUrl = host.dataset.componentsUrl ?? "/api/v1/page-builder/components";
  const sheets = parseCanvasStylesheets(host.dataset.canvasStylesheets);

  host.classList.add("pb-editor");
  host.textContent = tr("Loading the page builder…");

  let registry: ComponentDefinition[];
  let rootFields: RootFieldDefinition[];
  let lenses: Choice[];
  let itemTypes: Choice[];
  try {
    const response = await fetch(registryUrl, { credentials: "same-origin" });
    if (!response.ok) throw new Error(String(response.status));
    const body = (await response.json()) as RegistryResponse;
    registry = body.data;
    rootFields = body.root_fields ?? [];
    lenses = body.lenses ?? [];
    itemTypes = body.item_types ?? [];
  } catch (e) {
    host.textContent = tr("The page builder could not load its components ({error}).", { error: String(e) });
    return;
  }

  const previewUrl = host.dataset.previewUrl ?? "/api/v1/page-builder/preview";
  const ctx: EditorContext = {
    previewUrl,
    batcher: new PreviewBatcher({ url: previewUrl }),
    lenses,
    itemTypes,
    itemFields: parseChoices(host.dataset.itemFields),
  };
  const config = buildConfig(registry, ctx, rootFields);
  const rootNames = rootFields.map((f) => f.name);
  const initial = storedToPuck(parseStored(input.value));
  // Ids generated for components stored without one are part of the page.
  input.value = JSON.stringify(puckToStored(initial, rootNames));

  host.textContent = "";
  patchPuckMarkup(host);
  createRoot(host).render(
    <Puck
      config={config}
      data={initial}
      iframe={{ enabled: true }}
      onChange={(data) => {
        input.value = JSON.stringify(puckToStored(data as unknown as PuckData, rootNames));
      }}
      headerTitle={tr("Page builder")}
      overrides={{
        // The form's own Save button saves the page; Puck's Publish is not used.
        headerActions: () => <span className="pb-editor__hint">{tr("Saved with the form")}</span>,
        drawerItem: ({ children, name }) => <DrawerItem name={name}>{children}</DrawerItem>,
        iframe: ({ children, document: frame }) => (
          <CanvasFrame document={frame} sheets={sheets}>
            {children}
          </CanvasFrame>
        ),
      }}
    />,
  );
}

function mountAll(): void {
  document.querySelectorAll<HTMLElement>("[data-page-builder]").forEach((host) => {
    if (host.dataset.pageBuilderMounted) return;
    host.dataset.pageBuilderMounted = "1";
    void mount(host);
  });
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", mountAll);
} else {
  mountAll();
}
