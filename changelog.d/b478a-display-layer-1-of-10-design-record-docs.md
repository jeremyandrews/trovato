The display layer has a design record, `docs/design/display.md`: spreads lay
out a gather's results, lenses say how one item is seen in a context, looks say
how one field value is shown, image sets give an image its sizes and formats,
and one pure display plan decides what reaches a template. The record checks
what exists today against the code, names the bugs the layer fixes (a grid
gather falling back to a raw table, "Unformatted" failing to save, gather
headers, footers and pager styles ignored, item fields shown alphabetically,
unsanitized plugin view strings, and four image style faults), lists them in
`KNOWN-ISSUES.md`, and sets out the runs that build it. The glossary gains
spread, lens, look, image set and display plan. No code changes.
