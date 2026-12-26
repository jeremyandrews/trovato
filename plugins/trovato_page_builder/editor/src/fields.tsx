/**
 * Registry field definitions → Puck fields.
 *
 * Every field type the kernel validates has one mapping here, so a plugin's
 * component gets a working form from its `.component.toml` alone:
 *
 *   text          → text, or textarea when `multiline`
 *   rich_text     → textarea with a preview rendered by the kernel
 *   number        → number (min/max)
 *   heading_level → number 2–6
 *   url           → text
 *   boolean       → Yes/No radio
 *   select        → select
 *   image         → media library picker, alt text, decorative
 *   link          → object { url, label, new_tab }
 *   list          → array of the sub fields
 *   reference     → item search, or gather picker with its arguments
 *   lens          → select of the lenses the kernel offers
 *
 * Hidden fields (kept only so stored pages validate) get no form.
 */

import { FieldLabel } from "@measured/puck";
import type { Field, Fields } from "@measured/puck";
import React, { useEffect, useState } from "react";

import { tr } from "./i18n";
import type { Preview, PreviewBatcher } from "./preview";
import type { Choice, FieldDefinition, GatherArgument, GatherReferenceValue, ImageValue } from "./registry";

/** What a custom field needs from the page it is mounted on. */
export type EditorContext = {
  /** `POST` target that renders components as the page would. */
  previewUrl: string;
  /** The canvas's batched, cached previews; one is made if not given. */
  batcher?: PreviewBatcher;
  /** The lenses a `lens` field offers, labelled. */
  lenses?: Choice[];
  /** The content types an item reference without its own may search. */
  itemTypes?: Choice[];
  /** This page's own fields, which a gather argument may be read from. */
  itemFields?: Choice[];
};

/** Built when a field is, so the words are in the viewer's language. */
function yesNo() {
  return [
    { label: tr("Yes"), value: true },
    { label: tr("No"), value: false },
  ];
}

function labelOf(field: FieldDefinition): string | undefined {
  return field.label ?? undefined;
}

/** The Puck field for one registry field, or `null` for a hidden one. */
export function puckField(field: FieldDefinition, ctx: EditorContext, isKernel = true): Field | null {
  if (field.hidden) return null;
  const label = labelOf(field);
  const withLabel = <T extends object>(f: T): T => (label ? { ...f, label } : f);

  switch (field.type) {
    case "text":
      return withLabel({ type: field.multiline ? "textarea" : "text" } as Field);
    case "url":
      return withLabel({ type: "text" } as Field);
    case "rich_text":
      return withLabel({
        type: "custom",
        render: ({ name, value, onChange, readOnly }) => (
          <RichTextField
            label={label ?? name}
            value={(value as string) ?? ""}
            onChange={onChange}
            readOnly={readOnly}
            maxLength={field.max_length}
            ctx={ctx}
          />
        ),
      } as Field);
    case "number":
      return withLabel({
        type: "number",
        ...(field.min !== undefined ? { min: field.min } : {}),
        ...(field.max !== undefined ? { max: field.max } : {}),
      } as Field);
    case "heading_level":
      return withLabel({ type: "number", min: 2, max: 6 } as Field);
    case "boolean":
      return withLabel({ type: "radio", options: yesNo() } as Field);
    case "select":
      return withLabel({
        type: "select",
        options: field.options.map((o) => ({ label: o.label ?? o.value, value: o.value })),
      } as Field);
    case "image":
      return withLabel({
        type: "custom",
        render: ({ name, value, onChange, readOnly }) => (
          <ImageField
            label={label ?? name}
            help={field.help}
            value={(value as ImageValue) ?? {}}
            onChange={onChange}
            readOnly={readOnly}
          />
        ),
      } as Field);
    case "link":
      return withLabel({
        type: "object",
        objectFields: {
          url: { type: "text", label: tr("URL") },
          label: { type: "text", label: tr("Label") },
          new_tab: { type: "radio", label: tr("Open in a new tab"), options: yesNo() },
        },
      } as Field);
    case "list": {
      const arrayFields = puckFields(field.fields, ctx, isKernel);
      const summaryField = field.fields.find(
        (f) => !f.hidden && (f.type === "text" || f.type === "rich_text"),
      );
      return withLabel({
        type: "array",
        arrayFields,
        ...(field.default_item ? { defaultItemProps: field.default_item } : {}),
        ...(field.min_items !== undefined ? { min: field.min_items } : {}),
        ...(field.max_items !== undefined ? { max: field.max_items } : {}),
        // The standard components keep Puck's own "Item n" summaries, as before.
        ...(!isKernel && summaryField
          ? {
              getItemSummary: (item: Record<string, unknown>, i?: number) =>
                (typeof item?.[summaryField.name] === "string" && (item[summaryField.name] as string)) ||
                tr("Item {n}", { n: (i ?? 0) + 1 }),
            }
          : {}),
      } as Field);
    }
    case "lens":
      return withLabel({
        type: "select",
        options: (ctx.lenses ?? []).map((l) => ({ label: l.label, value: l.value })),
      } as Field);
    case "reference":
      return withLabel({
        type: "custom",
        render: ({ name, value, onChange, readOnly }) =>
          field.target === "gather" ? (
            <GatherReferenceField
              label={label ?? name}
              value={(value as GatherReferenceValue) ?? ""}
              onChange={onChange}
              readOnly={readOnly}
              itemFields={ctx.itemFields ?? []}
            />
          ) : (
            <ItemReferenceField
              label={label ?? name}
              itemType={field.item_type}
              itemTypes={ctx.itemTypes ?? []}
              value={(value as string) ?? ""}
              onChange={onChange}
              readOnly={readOnly}
            />
          ),
      } as Field);
  }
}

/** The Puck fields for a list of registry fields, hidden ones left out. */
export function puckFields(fields: FieldDefinition[], ctx: EditorContext, isKernel = true): Fields {
  const out: Fields = {};
  for (const field of fields) {
    const f = puckField(field, ctx, isKernel);
    if (f) out[field.name] = f;
  }
  return out;
}

/** The props a new component starts with: each visible field's default. */
export function defaultProps(fields: FieldDefinition[]): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const field of fields) {
    if (!field.hidden && field.default !== undefined) out[field.name] = field.default;
  }
  return out;
}

// ---------------------------------------------------------------------------
// Custom fields
// ---------------------------------------------------------------------------

const inputStyle: React.CSSProperties = {
  width: "100%",
  boxSizing: "border-box",
  padding: "6px 8px",
  border: "1px solid var(--puck-color-grey-09, #ccc)",
  borderRadius: 4,
  font: "inherit",
};

function RichTextField(props: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  readOnly?: boolean;
  maxLength?: number;
  ctx: EditorContext;
}) {
  const { label, value, onChange, readOnly, maxLength, ctx } = props;
  const [preview, setPreview] = useState<string | null>(null);
  const [showPreview, setShowPreview] = useState(false);

  useEffect(() => {
    if (!showPreview) return;
    const timer = setTimeout(() => {
      renderPreview(ctx, { type: "TextBlock", props: { content: value } })
        .then((r) => setPreview(r.html))
        .catch(() => setPreview(null));
    }, 250);
    return () => clearTimeout(timer);
  }, [value, showPreview, ctx]);

  const count = value.length;
  return (
    <FieldLabel label={label} el="div">
      <textarea
        style={{ ...inputStyle, minHeight: 120 }}
        // FieldLabel draws its label as a div here (the field holds a
        // button too), so the textarea is named by the same words.
        aria-label={label}
        value={value}
        readOnly={readOnly}
        onChange={(e) => onChange(e.currentTarget.value)}
      />
      <div style={{ display: "flex", justifyContent: "space-between", fontSize: 12, marginTop: 4 }}>
        <button type="button" onClick={() => setShowPreview((s) => !s)}>
          {showPreview ? tr("Hide preview") : tr("Preview")}
        </button>
        <span aria-live="polite" style={{ color: maxLength && count > maxLength ? "#b91c1c" : undefined }}>
          {maxLength ? tr("Markdown · {count}/{max}", { count, max: maxLength }) : tr("Markdown")}
        </span>
      </div>
      {showPreview && (
        <div
          className="pb-rich-text-preview"
          style={{ marginTop: 8, padding: 8, border: "1px dashed #ccc", borderRadius: 4 }}
          // The kernel's sanitized rendering of this Markdown.
          dangerouslySetInnerHTML={{ __html: preview ?? "" }}
        />
      )}
    </FieldLabel>
  );
}

type MediaPickerApi = {
  open: (opts: {
    type?: string;
    onSelect: (media: { url?: string; uri?: string; filename?: string; alt?: string }) => void;
  }) => void;
};

function ImageField(props: {
  label: string;
  help?: string;
  value: ImageValue;
  onChange: (v: ImageValue) => void;
  readOnly?: boolean;
}) {
  const { label, help, value, onChange, readOnly } = props;
  const picker = (window as unknown as { MediaPicker?: MediaPickerApi }).MediaPicker;
  const set = (patch: Partial<ImageValue>) => onChange({ ...value, ...patch });
  const missingAlt = !!value.src && !value.decorative && !(value.alt ?? "").trim();

  return (
    <FieldLabel label={label} el="div">
      {value.src ? (
        <img
          src={value.src}
          alt=""
          style={{ maxWidth: "100%", maxHeight: 120, display: "block", marginBottom: 6, borderRadius: 4 }}
        />
      ) : null}
      <div style={{ display: "flex", gap: 6, marginBottom: 6 }}>
        <button
          type="button"
          disabled={readOnly || !picker}
          onClick={() =>
            picker?.open({
              type: "image",
              onSelect: (media) => set({ src: media.url ?? media.uri ?? "" }),
            })
          }
        >
          {tr("Choose from media library")}
        </button>
        {value.src ? (
          <button type="button" disabled={readOnly} onClick={() => onChange({})}>
            {tr("Remove")}
          </button>
        ) : null}
      </div>
      <input
        style={inputStyle}
        aria-label={tr("{label}: image URL", { label })}
        placeholder={tr("/files/… or https://…")}
        value={value.src ?? ""}
        readOnly={readOnly}
        onChange={(e) => set({ src: e.currentTarget.value })}
      />
      <input
        style={{ ...inputStyle, marginTop: 6 }}
        aria-label={tr("{label}: alt text", { label })}
        placeholder={tr("Alt text")}
        value={value.alt ?? ""}
        readOnly={readOnly || value.decorative}
        aria-invalid={missingAlt}
        onChange={(e) => set({ alt: e.currentTarget.value })}
      />
      <label style={{ display: "flex", gap: 6, alignItems: "center", marginTop: 6, fontSize: 13 }}>
        <input
          type="checkbox"
          checked={!!value.decorative}
          disabled={readOnly}
          onChange={(e) => set({ decorative: e.currentTarget.checked })}
        />
        {tr("Decorative (no alt text)")}
      </label>
      {missingAlt ? (
        <p role="alert" style={{ color: "#b91c1c", fontSize: 12, margin: "4px 0 0" }}>
          {tr("An image needs alt text, or must be marked decorative.")}
        </p>
      ) : help ? (
        <p style={{ fontSize: 12, margin: "4px 0 0" }}>{help}</p>
      ) : null}
    </FieldLabel>
  );
}

export type Found = { id: string; title: string };

/** A gather the editor may list, with the arguments it declares. */
export type GatherChoice = { id: string; title: string; arguments: string[] };

/** A gather as `/api/v1/queries` and `/api/v1/query/{id}` describe it. */
type GatherDescription = { query_id: string; label: string; arguments?: string[] };

/** The editor's choice for a gather the API described. */
export function gatherChoice(q: GatherDescription): GatherChoice {
  return { id: q.query_id, title: q.label, arguments: q.arguments ?? [] };
}

/**
 * `choices` with `found` added once: the gather a stored reference names
 * that the listed window did not hold, read on its own.
 */
export function withChoice(choices: GatherChoice[], found: GatherChoice | null): GatherChoice[] {
  return found && !choices.some((c) => c.id === found.id) ? [...choices, found] : choices;
}

/**
 * Search items of `type` whose title holds `query`, after `delayMs`, and
 * give `setChoices` the answer. Returns the cancel the search's effect
 * runs when the type or the query changes: an answer that arrives after it
 * is dropped, so a slow answer to an earlier search never replaces a newer
 * one. A query too short to search clears the results at once.
 */
export function startItemSearch(
  type: string,
  query: string,
  setChoices: (found: Found[]) => void,
  find: (type: string, query: string) => Promise<Found[]> = findItems,
  delayMs = 200,
): () => void {
  if (!type || query.length < 2) {
    setChoices([]);
    return () => {};
  }
  let current = true;
  const timer = setTimeout(() => {
    find(type, query).then(
      (found) => {
        if (current) setChoices(found);
      },
      () => {
        if (current) setChoices([]);
      },
    );
  }, delayMs);
  return () => {
    current = false;
    clearTimeout(timer);
  };
}

/** The first items of `type` whose title holds `query`. */
function findItems(type: string, query: string): Promise<Found[]> {
  const params = new URLSearchParams({ type, q: query, per_page: "10" });
  return fetch(`/api/v1/items/autocomplete?${params}`, { credentials: "same-origin" })
    .then((r) => (r.ok ? r.json() : { data: [] }))
    .then((page: { data: Found[] }) => page.data);
}

/** The id a stored gather reference names: its string, or its `id`. */
export function gatherId(value: GatherReferenceValue | undefined | null): string {
  if (!value) return "";
  return typeof value === "string" ? value : value.id ?? "";
}

/** The arguments a stored gather reference gives its gather. */
export function gatherArgs(value: GatherReferenceValue | undefined | null): Record<string, GatherArgument> {
  return value && typeof value === "object" && value.args ? value.args : {};
}

/**
 * The value to store for gather `id` with `args`: the plain id when it has
 * no argument (as every page stored before arguments existed), else
 * `{ id, args }`. An argument left blank is not stored.
 */
export function gatherValue(id: string, args: Record<string, GatherArgument>): GatherReferenceValue {
  const kept: Record<string, GatherArgument> = {};
  for (const [name, arg] of Object.entries(args)) {
    if (typeof arg === "string" ? arg !== "" : arg.from !== "item.") kept[name] = arg;
  }
  return id && Object.keys(kept).length > 0 ? { id, args: kept } : id;
}

/** Choose a gather, and give each argument it declares a value. */
function GatherReferenceField(props: {
  label: string;
  value: GatherReferenceValue;
  onChange: (v: GatherReferenceValue) => void;
  readOnly?: boolean;
  itemFields: Choice[];
}) {
  const { label, value, onChange, readOnly, itemFields } = props;
  const [listed, setListed] = useState<GatherChoice[] | null>(null);
  const [found, setFound] = useState<GatherChoice | null>(null);
  const id = gatherId(value);
  const args = gatherArgs(value);
  const choices = withChoice(listed ?? [], found);

  useEffect(() => {
    let current = true;
    fetch("/api/v1/queries?per_page=500", { credentials: "same-origin" })
      .then((r) => (r.ok ? r.json() : { data: [] }))
      .then((page: { data: GatherDescription[] }) => {
        if (current) setListed(page.data.map(gatherChoice));
      })
      .catch(() => {
        if (current) setListed([]);
      });
    return () => {
      current = false;
    };
  }, []);

  // A gather the reference names that the listed window does not hold is
  // read on its own, so its arguments can still be given.
  const missing = listed !== null && id !== "" && !listed.some((c) => c.id === id) && found?.id !== id;
  useEffect(() => {
    if (!missing) return;
    let current = true;
    fetch(`/api/v1/query/${encodeURIComponent(id)}`, { credentials: "same-origin" })
      .then((r) => (r.ok ? r.json() : null))
      .then((q: GatherDescription | null) => {
        if (current && q?.query_id === id) setFound(gatherChoice(q));
      })
      .catch(() => {});
    return () => {
      current = false;
    };
  }, [missing, id]);

  const chosen = choices.find((c) => c.id === id);
  const setArg = (name: string, arg: GatherArgument) => onChange(gatherValue(id, { ...args, [name]: arg }));

  return (
    <FieldLabel label={label} el="div">
      <select
        style={inputStyle}
        value={id}
        disabled={readOnly}
        aria-label={tr("{label}: gather", { label })}
        // A gather of its own takes arguments of its own.
        onChange={(e) => onChange(e.currentTarget.value)}
      >
        <option value="">{tr("— None —")}</option>
        {choices.map((c) => (
          <option key={c.id} value={c.id}>
            {c.title}
          </option>
        ))}
        {id && !chosen ? <option value={id}>{id}</option> : null}
      </select>
      {chosen && chosen.arguments.length > 0 ? (
        <fieldset style={{ border: 0, padding: 0, margin: "8px 0 0" }}>
          <legend style={{ fontSize: 13, fontWeight: 600 }}>{tr("Filter the listing")}</legend>
          {chosen.arguments.map((name) => (
            <GatherArgumentInput
              key={name}
              name={name}
              value={args[name] ?? ""}
              itemFields={itemFields}
              readOnly={readOnly}
              onChange={(arg) => setArg(name, arg)}
            />
          ))}
        </fieldset>
      ) : null}
    </FieldLabel>
  );
}

/** One argument: a fixed value, or a field of this page's item. */
function GatherArgumentInput(props: {
  name: string;
  value: GatherArgument;
  itemFields: Choice[];
  readOnly?: boolean;
  onChange: (v: GatherArgument) => void;
}) {
  const { name, value, itemFields, readOnly, onChange } = props;
  const fromField = typeof value === "object";
  const field = fromField ? value.from.replace(/^item\./, "") : "";
  const base = `pb-arg-${name}-${React.useId().replace(/:/g, "")}`;
  return (
    <div role="group" aria-labelledby={`${base}-name`} style={{ marginTop: 6 }}>
      <div id={`${base}-name`} style={{ fontSize: 13 }}>
        {tr("Filter by {label}", { label: humanize(name) })}
      </div>
      <label style={{ display: "inline-flex", gap: 4, marginRight: 12, fontSize: 13 }}>
        <input
          type="radio"
          name={`${base}-source`}
          checked={!fromField}
          disabled={readOnly}
          onChange={() => onChange("")}
        />
        {tr("A fixed value")}
      </label>
      <label style={{ display: "inline-flex", gap: 4, fontSize: 13 }}>
        <input
          type="radio"
          name={`${base}-source`}
          checked={fromField}
          disabled={readOnly || itemFields.length === 0}
          onChange={() => onChange({ from: `item.${itemFields[0]?.value ?? ""}` })}
        />
        {tr("From this page's field")}
      </label>
      {fromField ? (
        <select
          style={{ ...inputStyle, marginTop: 4 }}
          aria-label={tr("Field for {label}", { label: humanize(name) })}
          value={field}
          disabled={readOnly}
          onChange={(e) => onChange({ from: `item.${e.currentTarget.value}` })}
        >
          {itemFields.map((f) => (
            <option key={f.value} value={f.value}>
              {f.label}
            </option>
          ))}
        </select>
      ) : (
        <input
          style={{ ...inputStyle, marginTop: 4 }}
          aria-label={tr("Value for {label}", { label: humanize(name) })}
          value={typeof value === "string" ? value : ""}
          readOnly={readOnly}
          onChange={(e) => onChange(e.currentTarget.value)}
        />
      )}
    </div>
  );
}

/** Pick an item by its title, of the field's content type or of one chosen here. */
function ItemReferenceField(props: {
  label: string;
  itemType?: string;
  itemTypes: Choice[];
  value: string;
  onChange: (v: string) => void;
  readOnly?: boolean;
}) {
  const { label, itemType, itemTypes, value, onChange, readOnly } = props;
  const [query, setQuery] = useState("");
  const [choices, setChoices] = useState<Found[]>([]);
  const [pickedType, setPickedType] = useState(itemType ?? itemTypes[0]?.value ?? "");
  const searchType = itemType ?? pickedType;

  useEffect(() => startItemSearch(searchType, query, setChoices), [query, searchType]);

  return (
    <FieldLabel label={label} el="div">
      {!itemType && itemTypes.length > 0 ? (
        <select
          style={inputStyle}
          aria-label={tr("{label}: content type", { label })}
          value={pickedType}
          disabled={readOnly}
          onChange={(e) => {
            setPickedType(e.currentTarget.value);
            setChoices([]);
          }}
        >
          {itemTypes.map((t) => (
            <option key={t.value} value={t.value}>
              {t.label}
            </option>
          ))}
        </select>
      ) : null}
      {searchType ? (
        <>
          <input
            style={{ ...inputStyle, marginTop: 6 }}
            aria-label={tr("{label}: search by title", { label })}
            placeholder={tr("Search by title…")}
            value={query}
            readOnly={readOnly}
            onChange={(e) => setQuery(e.currentTarget.value)}
          />
          {choices.length > 0 ? (
            <ul style={{ listStyle: "none", padding: 0, margin: "4px 0 0" }}>
              {choices.map((c) => (
                <li key={c.id}>
                  <button
                    type="button"
                    onClick={() => {
                      onChange(c.id);
                      setChoices([]);
                      setQuery(c.title);
                    }}
                  >
                    {c.title}
                  </button>
                </li>
              ))}
            </ul>
          ) : null}
        </>
      ) : null}
      <details style={{ marginTop: 6, fontSize: 12 }}>
        <summary>{tr("Item id")}</summary>
        <input
          style={{ ...inputStyle, marginTop: 4 }}
          aria-label={tr("{label}: item id", { label })}
          placeholder={tr("Item id")}
          value={value}
          readOnly={readOnly}
          onChange={(e) => onChange(e.currentTarget.value.trim())}
        />
      </details>
    </FieldLabel>
  );
}

// ---------------------------------------------------------------------------
// Server preview
// ---------------------------------------------------------------------------


/** Ask the kernel to render one component exactly as a page would. */
export async function renderPreview(
  ctx: EditorContext,
  component: { type: string; props: Record<string, unknown> },
): Promise<Preview> {
  const response = await fetch(ctx.previewUrl, {
    method: "POST",
    credentials: "same-origin",
    // No CSRF token: the endpoint changes nothing, and tokens are single
    // use, so sending the page's would spend the one the form posts.
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ component }),
  });
  if (!response.ok) throw new Error(`preview failed: ${response.status}`);
  return response.json();
}

/** An argument's name as words: `tag_id` reads "Tag id". */
export function humanize(name: string): string {
  const words = name.replace(/_/g, " ").trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
}
