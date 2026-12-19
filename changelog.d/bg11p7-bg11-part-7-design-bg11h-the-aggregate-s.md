**Behavior change:** a tag page now pages by cursor over a new ordered index, `item_tag_index`, with "Next" and "Previous" links and no total; run `trovato aggregates rebuild` once after upgrading, or tag pages list only items saved since. A tag page that includes the tag's descendants, a plugin's gather and an offset display keep the counted pager.

Item counts are kept by delta in `item_aggregate`, in the transaction of each item write; `trovato aggregates rebuild [name]` recounts them online. The category admin screen shows administrators each tag's published uses and can sort by them.
