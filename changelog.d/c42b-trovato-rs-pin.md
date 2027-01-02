A full load of trovato.rs onto a hosted network keeps its rewritten posts.
`deploy/hosted/sites/trovato-rs/setup.sh` pinned trovato-site at a commit from
before the seven news and blog posts, `/why` and `/get-started` were rewritten,
so the next load would have put the old text back. It pins the commit that holds
the new text. Nothing else the script loads has changed.
`deploy/hosted/sites/trovato-rs/STATUS.md` says which of those pages were loaded
onto https://trovato.rs, and which live pages differ from the pin.
