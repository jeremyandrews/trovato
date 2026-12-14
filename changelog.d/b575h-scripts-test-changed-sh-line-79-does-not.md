`./scripts/pre-commit-check.sh` failed its "CI timing scripts" check on
every Mac: `scripts/test-changed.sh` did not parse under macOS `/bin/bash`
3.2 ("syntax error near unexpected token `;;'" at line 79), so the test of
its selection logic exited the whole check. Bash 3.2 ends a `$( )` command
substitution at the first `)` of a case pattern written without its leading
`(`, and the script builds its package and target tables in two such
substitutions; the second (line 91) was hidden behind the first. Both case
statements now use the `("$ROOT")` pattern form, which every bash parses;
the script's output is unchanged. CI's Linux jobs run bash 5 and never saw
it, so a new job, "Scripts under macOS bash 3.2", runs `/bin/bash -n` on
every tracked shell script on a macOS runner and runs the timing scripts'
tests with `/bin/bash` first on `PATH`.
