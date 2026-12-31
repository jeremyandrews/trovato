`scripts/kubeconform.sh` runs kubeconform again when `KUBECONFORM` is not set.
The script wrapped the program in a shell function of the same name, and the
function ran `"${KUBECONFORM:-kubeconform}"`: with the variable unset that name
was the function itself, so it called itself until the shell ran out of memory,
44 GB on one Mac, or crashed. CI sets `KUBECONFORM` to a path, so CI never reached
it; any local run with the variable unset or set to `kubeconform` did, whether
of the script itself, of `scripts/ci-infra-check.sh` or of
`./scripts/pre-commit-check.sh` with kubeconform installed.
The function now has a name of its own and runs the program through `command`,
and `scripts/ci-kubeconform-test.sh` runs the script with the variable unset
and with it set to the bare name, failing within seconds if the call ever
loops again.
