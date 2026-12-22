-- filtered_html keeps a table's caption (BG27ga). Every table in text is drawn
-- inside a scroll box a screen reader names by the caption, so a caption
-- written in filtered_html must survive the filter.
--
-- Only a row still equal to the seed the highlighting migration wrote (as
-- JSONB) gains `caption`. A filtered_html a site edited keeps its own list;
-- it adds <caption> to Allowed HTML tags at
-- /admin/config/formats/filtered_html/edit.
--
-- Expand then contract: no column changes. The previous release reading the
-- longer list allows one more harmless tag.

UPDATE text_format
SET allowed_tags = '["p", "br", "strong", "b", "em", "i", "u", "s", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "a", "blockquote", "pre", "code", "table", "caption", "thead", "tbody", "tr", "th", "td", "img", "hr", "span", "div"]'::jsonb,
    changed = EXTRACT(EPOCH FROM NOW())::BIGINT
WHERE format = 'filtered_html'
  AND allowed_tags = '["p", "br", "strong", "b", "em", "i", "u", "s", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "a", "blockquote", "pre", "code", "table", "thead", "tbody", "tr", "th", "td", "img", "hr", "span", "div"]'::jsonb;
