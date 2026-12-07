# trovato_field_kind_ref

The worked example of a plugin field kind (see "Field kinds" in
`docs/plugin-development.md`). It declares `trovato_field_kind_ref:point` with
parts `lat` and `lon` (numbers, required) and `label` (text), refuses
coordinates outside the globe, normalises both to six decimals, and renders
its own markup. It is a test and documentation aid and is not enabled by
default.

The special labels `trap`, `spin`, `short` make the validate tap trap, run past
its time budget, or answer the wrong number of values, `broken` makes the
render tap answer the wrong number of fragments and `rtrap` makes it trap: they exist so the kernel's
failure handling can be tested.
