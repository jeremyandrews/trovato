#!/usr/bin/env bash
#
# No fixed path under the system temporary directory in Rust code (B575m).
#
# Two test processes on one machine (two local shard lanes, a flake hunt, two
# worktrees) share one temporary directory. A test that writes
# `std::env::temp_dir().join("some_fixed_name")` collides with its twin in the
# other process: one deletes the directory while the other still reads it, and
# a test fails for no reason of its own (e2e_invocation_test did, B575m).
#
# Every statement that names the system temporary directory must make the
# path unique to the process and the test: a `tempfile` directory, or a name
# carrying a `Uuid` or `std::process::id()`. The check reads each statement
# from the line naming `temp_dir` (or a "/tmp", "/var/tmp" or "TMPDIR"
# literal) to the `;` or `{` that ends it, up to eight lines, comments left
# out, and fails when none of those appears in it. A `tempfile` builder with
# `rand_bytes(0)` or a `persist` to a named path is not unique.
#
# Checked: every tracked or new `.rs` file under crates/ and plugins/. Comments are
# not read. A line that has to stay (a "/tmp" string that is never written, a
# path built from a name that is already unique) is listed in
# scripts/test-temp-paths-allowlist.txt as
#
#   <path> | <text the line contains> | <why it stays>
#
# matched by path and a fixed substring. An entry no flagged line matches any
# more fails too, so the list cannot grow stale.
#
#   ./scripts/test-temp-paths-check.sh           check this checkout
#   ./scripts/test-temp-paths-check.sh <dir>     check another tree
#
# TEST_TEMP_PATHS_ALLOWLIST names another allow list (the script test uses it).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="${1:-$HERE/..}"
ALLOW="${TEST_TEMP_PATHS_ALLOWLIST:-$HERE/test-temp-paths-allowlist.txt}"
cd "$ROOT"

# A checkout's own files (tracked and new ones, not ignored ones); a tree that is
# not the top of a checkout (a fixture, an export) is read with find.
if [ "$(git rev-parse --show-toplevel 2>/dev/null)" = "$(pwd -P)" ]; then
    list() { git ls-files -z --cached --others --exclude-standard -- 'crates/*.rs' 'plugins/*.rs'; }
else
    list() { find crates plugins -name '*.rs' -print0 2>/dev/null || true; }
fi

read -r -d '' program << 'PERL' || true
use strict;
use warnings;

my $allow_file = $ENV{ALLOW};
my @allow;
if (-f $allow_file) {
    open my $a, '<', $allow_file or die "cannot read $allow_file: $!";
    while (my $line = <$a>) {
        chomp $line;
        next if $line =~ /^\s*(#|$)/;
        my ($path, $text, $why) = split / \| /, $line, 3;
        unless (defined $why && length $why) {
            print "$allow_file: entry without a reason: $line\n";
            $main::bad = 1;
            next;
        }
        push @allow, { path => $path, text => $text, used => 0 };
    }
    close $a;
}

local $/ = "\0";
my @files = <STDIN>;
chomp @files;
my $fails = 0;
for my $f (@files) {
    next unless -f $f;    # listed by git but deleted in the working tree
    open my $fh, '<', $f or die "cannot read $f: $!";
    local $/ = "\n";
    my @l = <$fh>;
    close $fh;
    for my $i (0 .. $#l) {
        my $line = $l[$i];
        next if $line =~ m{^\s*//};
        (my $code = $line) =~ s{\s//.*$}{};
        next unless $code =~ /env::temp_dir\b|\btemp_dir\(\)|"TMPDIR"|"\/(private\/|var\/)?tmp(\/|")/;
        # The statement, without trailing comments, to the line that ends it
        # (a `;` or a `{` opening a block).
        my $stmt = '';
        for my $k ($i .. ($i + 7 > $#l ? $#l : $i + 7)) {
            (my $part = $l[$k]) =~ s{\s//.*$}{};
            $stmt .= $part;
            last if $part =~ /[;{]\s*$/;
        }
        my $unique = $stmt =~ /\bUuid\b|\buuid::|process::id\(\)|\btempfile::/
            && $stmt !~ /rand_bytes\(\s*0\s*\)|\.persist\(/;
        next if $unique;
        my $allowed = 0;
        for my $e (@allow) {
            if ($e->{path} eq $f && index($line, $e->{text}) >= 0) {
                $e->{used} = 1;
                $allowed = 1;
            }
        }
        next if $allowed;
        my $n = $i + 1;
        $line =~ s/^\s+//;
        print "$f:$n: fixed temp path: $line";
        $fails++;
    }
}
for my $e (@allow) {
    next if $e->{used};
    print "$allow_file: stale entry, no flagged line matches: $e->{path} | $e->{text}\n";
    $fails++;
}
$fails++ if $main::bad;
if ($fails) {
    print "\nA path under the system temporary directory must be unique to the test:\n";
    print "use tempfile::tempdir(), or put a Uuid in the name (see scripts/test-temp-paths-check.sh).\n";
    exit 1;
}
PERL

list | ALLOW="$ALLOW" perl -e "$program"
echo "test-temp-paths-check: no fixed temp paths"
