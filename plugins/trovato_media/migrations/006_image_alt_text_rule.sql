-- The published image rule (BG15 part 2b): a published `image` media item
-- has alternative text or is marked decorative. Forward-only.
--
-- One `required_when` rule on the `image` type, whose `when` is a list of
-- conditions that must all hold: `decorative` is not checked (`""`, which an
-- image saved with no `decorative` value at all reads as too) and the item is
-- published (`status` is `"1"`). Compared as the form posts them, so stored
-- as text.
--
-- Added to the `image` type of kind `media` this plugin installs, on a new
-- install and on one already installed (005_media_types.sql ran before this
-- rule existed). The rule is appended to the type's rules: a site's own rules
-- on the type are kept as they are, and a type already holding this very rule
-- is left alone. Only an equal rule counts: a site rule whose list holds these
-- two conditions and more requires less, so the rule is added beside it. A
-- type whose `rules` is not a list is the site's to fix and is not touched.
-- A site's own type named `image` (`site_item_type`) is not this
-- plugin's and is not touched.
--
-- Compatible: the previous release reads a `when` list as a rule it cannot
-- use and skips it with a warning, so it keeps saving images as before.

UPDATE item_type t
SET settings = jsonb_set(
        t.settings,
        '{rules}',
        CASE WHEN jsonb_typeof(t.settings -> 'rules') = 'array'
             THEN t.settings -> 'rules'
             ELSE '[]'::jsonb
        END || jsonb_build_array(r.rule)
    )
FROM (SELECT '{"required_when": {"field": "alt", "when": [
          {"field": "decorative", "equals": ""},
          {"field": "status", "equals": "1"}
      ]}}'::jsonb AS rule) r
WHERE t.type = 'image'
  AND t.kind = 'media'
  AND t.plugin = 'trovato_media'
  AND COALESCE(jsonb_typeof(t.settings -> 'rules'), 'null') IN ('array', 'null')
  AND NOT EXISTS (
      SELECT 1
      FROM jsonb_array_elements(
          CASE WHEN jsonb_typeof(t.settings -> 'rules') = 'array'
               THEN t.settings -> 'rules'
               ELSE '[]'::jsonb
          END
      ) AS e(rule)
      WHERE e.rule = r.rule
  );
