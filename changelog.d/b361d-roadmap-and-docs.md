`ROADMAP.md` and the other documents that describe Trovato as it is today say what
it does and why, without an account of what the page or the code used to say. That
history is in this file, `UPGRADING.md` and git. The roadmap also stops listing as
open two security items and a dependency advisory that are closed.

The roadmap places the plugin registry at 1.0: the complete plan for the registry
and package format, and proof that a Trovato site can host it, are part of 1.0, and
whether it is built before or after is decided then. It rules out down migrations:
the way back from an upgrade is restoring a backup taken before it. An approximate
vector index would speed only the `SemanticSimilarity` Gather filter, and waits for
a real site that needs it.
