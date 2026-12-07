The Lean proofs of the item access rule, the axiom check and the 20,000 case
differential test now run inside the CI workflow on every pull request and every
push to `main`, as its `Lean` job, so a failing proof turns the CI run red. The
root cause: they ran as a separate workflow, so a pull request's CI run did not
include them and a merge judged by a green CI run could miss a red proof.
`.github/workflows/lean.yml` is now a reusable workflow that CI calls; it keeps
its nightly million case run on its own, outside CI.
