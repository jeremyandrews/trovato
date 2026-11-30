/**
 * The editor's interface words in the viewer's language.
 *
 * The page provides `window.trovatoText(source, args)`: the translation of an
 * English source, with `{name}` placeholders filled from `args`, or the
 * source itself when there is none. Without it (tests, a page that does not
 * provide it) the source is shown with its placeholders filled.
 *
 * Call `tr()` at render time, never at module scope: the page's text table
 * may not exist yet when this bundle evaluates.
 */
export function tr(source: string, args?: Record<string, string | number>): string {
  const w = (globalThis as { trovatoText?: (s: string, a?: Record<string, string | number>) => string });
  if (typeof w.trovatoText === "function") return w.trovatoText(source, args);
  return source.replace(/\{([a-z_]+)\}/g, (m, k) => (args && k in args ? String(args[k]) : m));
}
