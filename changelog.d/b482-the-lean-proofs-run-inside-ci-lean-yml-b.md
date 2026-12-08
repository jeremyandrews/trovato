The Lean proofs of the item access rule, the axiom check and the 20,000 case
differential test now run in every CI run for a pull request or push to
`main`, subject to CI's existing Markdown filter. A failing proof turns CI red.
Previously the proofs ran as a separate workflow, so a pull request's CI run
could pass while its proofs failed. The nightly million case run stays separate.
