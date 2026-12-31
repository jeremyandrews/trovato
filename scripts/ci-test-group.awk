# Read the output of one process that ran a group of targets
# (.config/ci-test-groups.txt) on stdin, and print it as each target's own, as
# if each had run alone. Used by run_group in scripts/ci-test-shard.sh; tested
# by scripts/ci-scripts-test.sh.
#
#   ENVIRON["GROUP"]     the group's name
#   ENVIRON["MEMBERS"]   its targets, in the order they are reported
#   ENVIRON["TESTS"]     every test the process was given, `<target>::<name>`
#   -v threads=N         the process's test threads
#
# libtest prints the tests of a process in the order they end, whichever target
# they belong to, and one time for all of them. So the results are held until
# the process ends and are then printed target by target, in the lines
# scripts/ci-test-timings.awk and scripts/ci-flake-hunt.sh read. Anything else
# the process prints passes on as it comes, and so does one line when a
# target's last test ends, so the log of a process that hangs says how far it
# got.
#
# The time of the process is shared out by the targets' own test times. So the
# targets' times add up to what the process took, and the one start of the app
# is counted once, spread over the group.
#
# Fails when the process did not report a test it was given, reported one twice
# or reported one it was not given. A target with an unreported test gets no
# `test result:` line, so it has no time either.
BEGIN {
  g = ENVIRON["GROUP"]
  nm = split(ENVIRON["MEMBERS"], member, " ")
  for (i = 1; i <= nm; i++) known[member[i]] = 1
  n = split(ENVIRON["TESTS"], test, /[ \n]+/)
  listed = 0
  for (i = 1; i <= n; i++) {
    if (test[i] == "") continue
    listed++
    want[test[i]] = 1
    left[target(test[i])]++
    total[target(test[i])]++
  }
  for (t in total) if (!(t in known)) { printf "::error::group %s was given tests of %s, which is not in it\n", g, t; bad = 1 }
  took = -1
}
function target(name) { return substr(name, 1, index(name, "::") - 1) }
function rest(name) { return substr(name, index(name, "::") + 2) }

# The lines libtest itself frames the run with: printed per target below.
/^running [0-9]+ tests?$/ { next }
/^test result: / {
  if (match($0, /finished in [0-9.]+s/)) took = substr($0, RSTART + 12, RLENGTH - 13) + 0
  in_failures = 0; block = ""
  next
}
/^failures:$/ { in_failures = 1; block = ""; next }
in_failures && /^---- .* stdout ----$/ { block = $2 }
in_failures && block != "" && (block in want) { output[block, ++lines[block]] = $0; next }
# The second `failures:` list, one name a line.
in_failures && /^    [^ ]+$/ && (substr($0, 5) in want) { next }

# A test's line. Looked for anywhere in the line, because what a child process
# prints without a line end comes before it.
match($0, /test [^ ]+( - should panic)? \.\.\. (ok|FAILED|ignored)/) {
  line = substr($0, RSTART)
  split(line, w, " ")
  name = w[2]
  if (name in want) {
    if (RSTART > 1) { print substr($0, 1, RSTART - 1); fflush() }
    if (name in result) { printf "::error::%s: %s ran twice\n", target(name), rest(name); bad = 1; next }
    t = target(name)
    result[name] = "test " substr(line, 6 + length(t) + 2)
    ran++
    if (line ~ /\.\.\. FAILED/) failed[t]++
    else if (line ~ /\.\.\. ignored/) ignored[t]++
    else passed[t]++
    if (match(line, /<[0-9.]+s>$/)) { own[t] += substr(line, RSTART + 1, RLENGTH - 3); all += substr(line, RSTART + 1, RLENGTH - 3) }
    if (--left[t] == 0) { printf "group %s: %s is done, %d of %d tests so far\n", g, t, ran, listed; fflush() }
    next
  }
  # At the start of a line it is libtest's own, for a test it was not given.
  if (RSTART == 1 && name ~ /::/) { printf "::error::group %s ran %s, which it was not given\n", g, name; bad = 1 }
}
{ print; fflush(); if ($0 ~ /[^ \t]/) last = $0 }

END {
  for (i = 1; i <= nm; i++) {
    t = member[i]
    printf "     Running tests/%s.rs (ci_shard_bundle::%s)\n", t, t
    printf "\nrunning %d tests\n", total[t]
    for (k = 1; k <= n; k++) if (test[k] != "" && target(test[k]) == t && (test[k] in result)) print result[test[k]]
    if (failed[t]) {
      printf "\nfailures:\n\n"
      for (k = 1; k <= n; k++) if (target(test[k]) == t ) for (l = 1; l <= lines[test[k]]; l++) print output[test[k], l]
      printf "\nfailures:\n"
      for (k = 1; k <= n; k++) if (target(test[k]) == t && (test[k] in result) && result[test[k]] ~ /\.\.\. FAILED/) print "    " test[k]
    }
    if (left[t] > 0) {
      for (k = 1; k <= n; k++)
        if (test[k] != "" && target(test[k]) == t && !(test[k] in result)) printf "::error::%s: %s did not finish\n", t, rest(test[k])
      bad = 1
      print ""
      continue
    }
    # A process that died gave no time of its own: its tests' over its threads.
    if (took < 0) secs = own[t] / (threads > 0 ? threads : 1)
    else secs = (all > 0 ? took * own[t] / all : took / nm)
    printf "\ntest result: %s. %d passed; %d failed; %d ignored; 0 measured; 0 filtered out; finished in %.3fs\n\n", \
      (failed[t] ? "FAILED" : "ok"), passed[t], failed[t], ignored[t], secs
  }
  if (ran != listed) {
    printf "::error::group %s ran %d of its %d listed tests\n", g, ran, listed
    if (took < 0 && last != "") printf "::error::group %s: the process stopped partway; the last it said: %s\n", g, last
    bad = 1
  }
  exit bad
}
