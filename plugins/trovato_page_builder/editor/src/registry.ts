/**
 * The component registry as `/api/v1/page-builder/components` serves it.
 *
 * One entry per component the kernel accepts: the standard set and every
 * enabled plugin's, each declared in a `<name>.component.toml` file. The
 * editor builds its component list, categories and field forms from this,
 * so a plugin's component appears here without any editor change.
 */

export type SelectOption = { value: string; label?: string | null; class?: string };

export type FieldKind =
  | { type: "text"; max_length?: number; min_length?: number; multiline: boolean }
  | { type: "rich_text"; max_length?: number; min_heading: number }
  | { type: "number"; min?: number; max?: number; integer: boolean }
  | { type: "heading_level" }
  | { type: "url" }
  | { type: "image"; alt_max_length: number }
  | { type: "link"; label_max_length: number }
  | { type: "select"; options: SelectOption[] }
  | { type: "boolean" }
  | {
      type: "list";
      fields: FieldDefinition[];
      min_items?: number;
      max_items?: number;
      default_item?: Record<string, unknown>;
    }
  | { type: "reference"; target: "item" | "gather"; limit: number; item_type?: string; lens?: string }
  | { type: "lens" };

export type FieldDefinition = FieldKind & {
  name: string;
  label?: string;
  help?: string;
  required: boolean;
  default?: unknown;
  hidden: boolean;
  deprecated?: string;
};

export type ComponentSource = { kind: "kernel" } | { kind: "plugin"; name: string };

export type ComponentDefinition = {
  type_name: string;
  label: string;
  category: string;
  description: string;
  fields: FieldDefinition[];
  zone_names: string[];
  has_zones: boolean;
  classes: string[];
  template: string;
  stylesheets: string[];
  /** ES modules the page links where the component is used. */
  scripts?: string[];
  /** Drawn by its plugin's code on every view, so it has no template. */
  live?: boolean;
  in_editor: boolean;
  source: ComponentSource;
};

/**
 * A page root field: a page level value (beyond the built in title) a plugin
 * declares in `components/<name>.root.toml`, served beside the components as
 * `root_fields`. Same format as a component field, plus who declared it.
 */
export type RootFieldDefinition = FieldDefinition & { source: ComponentSource };

/** The whole `/api/v1/page-builder/components` answer. */
/** A value the editor offers in a list, with its label in the viewer's language. */
export type Choice = { value: string; label: string };

export type RegistryResponse = {
  data: ComponentDefinition[];
  root_fields?: RootFieldDefinition[];
  /** The lenses a referenced item may be drawn through. */
  lenses?: Choice[];
  /** The content types an item reference may search. */
  item_types?: Choice[];
};

/** A gather reference argument: a fixed value, or a field of the page's item. */
export type GatherArgument = string | { from: string };

/** A gather reference's stored value: its id, or its id with arguments. */
export type GatherReferenceValue = string | { id: string; args?: Record<string, GatherArgument> };

/** An image field's value. */
export type ImageValue = { src?: string; alt?: string; decorative?: boolean };

/** A link field's value. */
export type LinkValue = { url?: string; label?: string; new_tab?: boolean };
