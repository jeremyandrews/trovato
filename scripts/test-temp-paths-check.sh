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
# path unique to the process and the test. The check reads each statement from
# the line naming `temp_dir` to the `;` or `{` that ends it, up to eight lines,
# comments left out, and accepts `temp_dir()` only when it is handed to a
# tempfile `*_in(...)` call or the `.join(...)` calls after it carry a new
# `Uuid` (not `Uuid::nil()` or `Uuid::max()`) or `std::process::id()`. A Uuid
# elsewhere in the statement (in the file contents, say) does not count. A
# "/tmp", "/var/tmp" or "TMPDIR" literal, `temp_dir` passed as a function and
# a tempfile name with `rand_bytes(0)` always fail.
#
# Checked: every tracked or new `.rs` file under crates/ and plugins/, test
# modules and the code beside them alike (a unit test lives in the same file).
# Comments are not read. A line that has to stay (a "/tmp" string that is never written, a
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

# A line without its comments: `/* ... */` on the line, then `// ...`
# (outside a string, roughly: a `//` at the start or after a space).
sub strip {
    my ($s) = @_;
    $s =~ s{/\*.*?\*/}{}g;
    $s =~ s{(^|\s)//.*$}{$1};
    return $s;
}

# The text of the balanced parentheses opening at $pos (which holds "("),
# strings skipped, or undef when they do not close within $s.
sub balanced {
    my ($s, $pos) = @_;
    my ($depth, $in_str) = (0, 0);
    for (my $j = $pos; $j < length $s; $j++) {
        my $c = substr $s, $j, 1;
        if ($in_str) {
            if ($c eq '\\') { $j++ } elsif ($c eq '"') { $in_str = 0 }
            next;
        }
        if ($c eq '"') { $in_str = 1 }
        elsif ($c eq '(') { $depth++ }
        elsif ($c eq ')') { $depth--; return substr($s, $pos, $j - $pos + 1) if $depth == 0 }
    }
    return undef;
}

# Something fresh in a path: a new Uuid (not the nil or max one), or the
# process id.
my $fresh = qr/\bUuid::(?!nil\b|max\b)[a-z_0-9]+\s*\(|process::id\(\)/;

# True when every use of the temporary directory in the statement names a path
# unique to the test: `temp_dir()` handed to a tempfile `*_in(...)`, or followed
# by `.join(...)` calls one of which carries something fresh. A "/tmp" or
# "TMPDIR" literal, `temp_dir` passed as a function, and a tempfile name with
# `rand_bytes(0)` are never unique.
sub unique_path {
    my ($stmt) = @_;
    return 0 if $stmt =~ /rand_bytes\(\s*0\s*\)|"TMPDIR"|"\/(private\/|var\/)?tmp(\/|")/;
    while ($stmt =~ /(?:\benv::temp_dir\b|\btemp_dir(?=\s*\())(\s*\(\s*\))?/g) {
        my ($start, $end, $called) = ($-[0], $+[0], defined $1);
        return 0 unless $called;
        next if substr($stmt, 0, $start) =~ /_in\(\s*(?:std::)?$/;
        my ($pos, $chain) = ($end, '');
        while (substr($stmt, $pos) =~ /^\s*\.join\s*\(/) {
            my $open = $pos + $+[0] - 1;
            # Unclosed within the lines read: the rest of the statement.
            my $args = balanced($stmt, $open) // substr($stmt, $open);
            $chain .= $args;
            $pos = $open + length $args;
        }
        return 0 unless $chain =~ $fresh;
    }
    return 1;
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
        my $code = strip($line);
        next unless $code =~ /env::temp_dir\b|\btemp_dir\s*\(\s*\)|"TMPDIR"|"\/(private\/|var\/)?tmp(\/|")|rand_bytes\(\s*0\s*\)/;
        # The statement, comments left out, to the line that ends it (a `;` or
        # a `{` opening a block).
        my $stmt = '';
        for my $k ($i .. ($i + 7 > $#l ? $#l : $i + 7)) {
            my $part = strip($l[$k]);
            $stmt .= $part;
            last if $part =~ /[;{]\s*$/;
        }
        next if unique_path($stmt);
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
    print "use tempfile::tempdir(), or join a name with a new Uuid (see scripts/test-temp-paths-check.sh).\n";
    exit 1;
}
PERL

list | ALLOW="$ALLOW" perl -e "$program"
echo "test-temp-paths-check: no fixed temp paths"
