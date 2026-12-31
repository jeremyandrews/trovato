#!/usr/bin/env bash
#
# Fail if a provenance comment names a release that has not shipped.
#
# A comment or doc that records when part of the contract arrived names the
# release it ships in: "Added by B273 in 0.106.0". `Cargo.toml` names the next
# release, so for a change merging now that is `Cargo.toml`'s version. The older
# form, "after X.Y.Z", meant "after release X.Y.Z shipped", and authors filled it
# in from `Cargo.toml`, so 21 lines said "after 0.106.0" for things that shipped
# in 0.106.0 (B486). See docs/design/Versioning.md, "Saying which release added
# something".
#
# A provenance mention is "in" or "after" followed by a three part version, with
# a run id (B273, B83b, B68.2) or the word "Added" on its line or the line
# before or after it. A comment wrapped across lines is read as one: the comment
# markers at the start of each line are dropped and the lines joined, so
# "(added by B80, after" on one line and "0.105.0)" on the next is checked. For
# each mention:
#
#   - "in X.Y.Z" must name Cargo.toml's version (the release being prepared)
#     or an existing v* tag;
#   - "after X.Y.Z" must name an existing v* tag older than Cargo.toml's
#     version.
#
# Scans every tracked file but CHANGELOG.md, UPGRADING.md and the notes waiting
# for it in upgrading.d/, which are history written in their own words, and this
# script and its test, which hold examples.
#
#   scripts/provenance-check.sh
#
# Needs the tags for the "after" rule: in CI the checkout fetches them.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
if [ -z "$version" ]; then
    echo "provenance-check: could not read [workspace.package] version from Cargo.toml" >&2
    exit 2
fi

tags=$(git tag -l 'v[0-9]*' | tr '\n' ' ')

# Perl reads the file list itself, NUL separated, and opens each path with a
# three argument open: a path is only ever a file name, never a command or an
# option. A file whose first 8 KiB hold a NUL is binary and is not read further.
read -r -d '' program << 'PERL' || true
use strict;
use warnings;

my $current = $ENV{VERSION};
my %tag = map { s/^v//r => 1 } split " ", $ENV{TAGS};
my $fails = 0;

sub cmpv {
    my @a = split /\./, $_[0];
    my @b = split /\./, $_[1];
    for my $i (0 .. 2) {
        return $a[$i] <=> $b[$i] if $a[$i] != $b[$i];
    }
    return 0;
}

local $/ = "\0";
while (my $file = <STDIN>) {
    chomp $file;
    open(my $fh, "<", $file) or next;
    binmode $fh;
    my $read = read($fh, my $text, 8192);
    if (!defined $read || $text =~ /\0/) { close $fh; next; }
    { local $/; my $rest = <$fh>; $text .= $rest if defined $rest; }
    close $fh;

    # Join the lines, without their comment markers, keeping where each began.
    my (@start, @raw);
    my $joined = "";
    for my $line (split /\n/, $text, -1) {
        push @raw, $line;
        (my $bare = $line) =~ s{^\s*(?://[/!]?|#+|\*+|--|;+)?\s*}{};
        push @start, length $joined;
        $joined .= "$bare ";
    }
    my $line_of = sub {
        my ($pos) = @_;
        my ($lo, $hi) = (0, $#start);
        while ($lo < $hi) {
            my $mid = int(($lo + $hi + 1) / 2);
            if ($start[$mid] <= $pos) { $lo = $mid } else { $hi = $mid - 1 }
        }
        return $lo;
    };

    while ($joined =~ /\b(in|after)\s+(\d+\.\d+\.\d+)\b(?!\.\d|-)/g) {
        my ($word, $ver, $at) = ($1, $2, $-[0]);
        my $first = $line_of->($at);
        my $last = $line_of->($+[0] - 1);
        my $lo = $first > 0 ? $first - 1 : 0;
        my $hi = $last < $#raw ? $last + 1 : $#raw;
        my $context = join " ", @raw[$lo .. $hi];
        next unless $context =~ /\bB\d+[a-z]?\b/ || $context =~ /\b[Aa]dded\b/;
        my $where = "$file:" . ($first + 1);
        my $problem;
        if ($word eq "in") {
            if (cmpv($ver, $current) > 0) {
                $problem = "\"in $ver\" names a release newer than the Cargo.toml version $current";
            } elsif (cmpv($ver, $current) < 0 && !$tag{$ver}) {
                $problem = "\"in $ver\" names a release that was never tagged (no v$ver)";
            }
        } elsif (!$tag{$ver}) {
            $problem = "\"after $ver\" names no v$ver tag; write \"in <the release it ships in>\"";
        } elsif (cmpv($ver, $current) >= 0) {
            $problem = "\"after $ver\" is not older than the Cargo.toml version $current; write \"in $current\"";
        }
        if ($problem) { print "$where: $problem\n"; $fails++; }
    }
}

if ($fails) {
    print "\n$fails provenance mention(s) name a release that has not shipped.\n";
    print "Name the release the item ships in: \"Added by B<n> in $current\".\n";
    exit 1;
}
PERL

git ls-files -z -- . \
    ':!CHANGELOG.md' ':!UPGRADING.md' ':!upgrading.d/[0-9]*.md' \
    ':!scripts/provenance-check.sh' ':!scripts/release-scripts-test.sh' |
    VERSION="$version" TAGS="$tags" perl -e "$program" || exit 1

echo "provenance-check: every provenance line names a shipped or next release ($version)"
