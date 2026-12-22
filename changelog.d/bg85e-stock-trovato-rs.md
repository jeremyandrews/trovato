trovato.rs loads onto a hosted network as a stock site. The network's plugin
catalogue pinned trovato-site at a commit whose plugin kernel 0.107 refuses, so
`deploy/aws/scripts/load-network.sh --trovato-rs` ended with no front page, no
docs, no news type and no Italian. trovato-site has no plugin any more: the
catalogue is empty, `build-network-image.sh` copies the kernel image unchanged
when it is, and `deploy/hosted/sites/trovato-rs/setup.sh` loads the site from its
config at a commit it pins itself. A plugin the site needs that the network does
not run is enabled for that site alone. A site the previous script loaded is
brought up to date in place: the gathers it left claimed the news feed's path,
which refused the whole import, and are emptied first. A rerun changes nothing.
`deploy/hosted/sites/trovato-rs/STATUS.md` lists what the hosted site still does
differently; the site's `/static/` images are the one a visitor sees first.
