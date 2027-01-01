## A tag's config file may hold `fields`

**Who this affects:** a site that adds fields to its tag type and moves config
files between installs with `trovato config export` and `trovato config import`.

**What changed:** the file of a tag that has values in those fields holds them
under `fields`; every other tag's file is as before. An import of a file
without the key leaves a tag's stored values alone, and the release before
ignores the key, so importing such a file there drops those values.

**What to do:** nothing, unless you import files exported by this release into
an install running the release before it: give that install this release first.
