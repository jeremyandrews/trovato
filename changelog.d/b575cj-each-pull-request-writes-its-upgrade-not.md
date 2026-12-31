An upgrade note is a file of its own under `upgrading.d/` until a release folds
it into `UPGRADING.md` with `scripts/upgrading-fold.sh`. Every branch used to add
its entry at the same line of `UPGRADING.md`, so any two with one conflicted. If
you run a build of `main`, read the notes in `upgrading.d/` as well.
