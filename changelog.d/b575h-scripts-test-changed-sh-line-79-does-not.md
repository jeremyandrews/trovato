`./scripts/pre-commit-check.sh` failed its "CI timing scripts" check on
every Mac: `scripts/test-changed.sh` did not parse under macOS `/bin/bash`
3.2 ("syntax error near unexpected token `;;'" at line 79), so the test of
its selection logic exited the whole check. Bash 3.2 ends a `$( )` command
substitution at the first `)` of a case pattern written without its leading
`(`, and the script builds its package and target tables in two such
substitutions; the second (line 92) was hidden behind the first. Both case
statements now use the `("$ROOT")` pattern form, which every bash parses;
the script's output is unchanged. CI's Linux jobs run bash 5 and never saw
it, so a new job, "Scripts under macOS bash 3.2", runs on a macOS runner.
`scripts/ci-check-bash32.sh` requires every tracked shell script (every
`*.sh` file and every file with a bash shebang) to parse under `/bin/bash`
and to use no construct newer than 3.2, such as `mapfile`, `declare -A` or
`${var,,}`, which 3.2 parses and fails on only when the line runs. The
job then runs the timing scripts' tests with `/bin/bash` first on `PATH`.
