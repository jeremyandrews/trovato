A site on a hosted network serves its own files under `/static/`, on its own
addresses only. `STATIC_DIR` is one tree for the whole install, so a site moved
onto a network lost every image its content links to there. `trovato site static
import <site> <directory>` stores a directory's images, PDFs and text files in
the install's file store under the site's prefix and removes what the directory
no longer holds; `trovato site static list <site>` prints them. The install's
own file wins a path both have, no script runs in a site's SVG, and removing a
site removes its files. `deploy/hosted/sites/trovato-rs/setup.sh` imports
trovato.rs's files, and adds only the languages a network lacks instead of
rewriting the ones it has.
