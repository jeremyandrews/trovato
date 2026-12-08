-- filtered_html keeps server side code highlighting (B346).
--
-- A format can now declare which values an allowed attribute may take, with a
-- trailing wildcard: `code: class="language-* hljs"` is stored as the string
-- `class="language-* hljs"` in the tag's array. The seeded filtered_html gains
-- `span` and `div` and the three declarations that keep a highlighted code
-- block (`<pre><code class="hljs language-rust">`, `<span class="hljs-keyword">`)
-- and no other class.
--
-- Only a row still equal to the original seed (as JSONB) is updated. A
-- filtered_html a site edited keeps its own lists; to get highlighting it adds
-- `code: class="language-* hljs"`, `pre: class="language-*"` and
-- `span: class="hljs-*"` to Allowed attributes, and <span> to Allowed HTML
-- tags, at /admin/config/formats/filtered_html/edit.
--
-- Expand then contract: no column changes. The previous release reading a
-- stored `class="language-* hljs"` treats it as an attribute name no element
-- carries, so it strips those classes as it always did and never widens
-- anything.

UPDATE text_format
SET allowed_tags = '["p", "br", "strong", "b", "em", "i", "u", "s", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "a", "blockquote", "pre", "code", "table", "thead", "tbody", "tr", "th", "td", "img", "hr", "span", "div"]'::jsonb,
    allowed_attributes = '{"a": ["href", "title", "target"], "code": ["class=\"language-* hljs\""], "img": ["src", "alt", "title", "width", "height"], "pre": ["class=\"language-*\""], "span": ["class=\"hljs-*\""], "td": ["colspan", "rowspan"], "th": ["colspan", "rowspan"]}'::jsonb,
    changed = EXTRACT(EPOCH FROM NOW())::BIGINT
WHERE format = 'filtered_html'
  AND allowed_tags = '["p", "br", "strong", "b", "em", "i", "u", "s", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "a", "blockquote", "pre", "code", "table", "thead", "tbody", "tr", "th", "td", "img", "hr"]'::jsonb
  AND allowed_attributes = '{"a": ["href", "title", "target"], "img": ["src", "alt", "title", "width", "height"], "td": ["colspan", "rowspan"], "th": ["colspan", "rowspan"]}'::jsonb;
