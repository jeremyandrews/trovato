`scripts/ci-check-docker-recipe.sh` no longer fails now and then on macOS. It
copied the manifests with one `tar` writing into another through a pipe. The
`tar` of macOS stops reading at the archive's end marker, so the one that writes
sometimes failed on the padding after it (`tar: Write error`), and the job
"Scripts under macOS bash 3.2" went red on a change that touched no script. The
archive now goes through a file.
