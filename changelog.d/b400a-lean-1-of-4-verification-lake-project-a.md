The item access rule has a Lean 4 model with machine checked proofs of what it
guarantees, under `verification/`. The model mirrors `decide_item_access` step
for step, and the Lean kernel proves six properties of it: default deny, no
Internal stage item for the anonymous visitor, exactly which steps can show an
unpublished item, a plugin's Deny beating every role grant, private group
content hidden from outsiders, pending and invited members, and more grants
never taking access away (with the one exception, `bypass group access`, proven
exactly). A new `Lean` workflow builds the proofs, fails on any axiom beyond
Lean's standard three, and runs a differential test that compares the Rust
function with the model's oracle on 20,000 generated cases per pull request and
a million nightly. The proofs are about the model; the differential test shows
the Rust agrees with it on every case tried, not on every input. A unit test fails
when a field is added to the access facts without the model following.
`verification/README.md` says what each property means and how to run it all
locally.
