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
# A provenance line is one that carries a run id (B273, B83b, B68.2) and the
# words "in" or "after" followed by a three part version, or that reads "Added
# in" or "Added after" followed by one. On such a line:
#
#   - every "in X.Y.Z" must name a version no newer than Cargo.toml's;
#   - every "after X.Y.Z" must name an existing v* tag older than Cargo.toml's
#     version.
#
# Scans every tracked file but CHANGELOG.md and UPGRADING.md, which are history
# written in their own words, and this script and its test, which hold examples.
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

# SC2016: the single quoted program is Perl, whose $ variables are its own.
# shellcheck disable=SC2016
git ls-files -z -- . \
    ':!CHANGELOG.md' ':!UPGRADING.md' \
    ':!scripts/provenance-check.sh' ':!scripts/release-scripts-test.sh' |
    VERSION="$version" TAGS="$tags" xargs -0 perl -ne '
        BEGIN {
            our $fails = 0;
            our %tag = map { s/^v//r => 1 } split " ", $ENV{TAGS};
            sub cmpv {
                my @a = split /\./, $_[0];
                my @b = split /\./, $_[1];
                for my $i (0 .. 2) {
                    return $a[$i] <=> $b[$i] if $a[$i] != $b[$i];
                }
                return 0;
            }
        }
        # Skip binary files: a NUL in the first line read is enough of a sign.
        if ($. == 1) { $skip = /\0/ ? 1 : 0; }
        if (!$skip) {
            my $v = qr/(\d+\.\d+\.\d+)\b(?!\.\d|-)/;
            my $run_id = /\bB\d+[a-z]?\b/;
            my $added = /\b[Aa]dded (?:in|after) \d+\.\d+\.\d+/;
            if ($run_id || $added) {
                while (/\b(in|after) $v/g) {
                    my ($word, $ver) = ($1, $2);
                    my $where = "$ARGV:$.";
                    if ($word eq "in" && cmpv($ver, $ENV{VERSION}) > 0) {
                        print "$where: \"in $ver\" names a release newer than the Cargo.toml version $ENV{VERSION}\n";
                        $fails++;
                    } elsif ($word eq "after" && !$tag{$ver}) {
                        print "$where: \"after $ver\" names no v$ver tag; write \"in <the release it ships in>\"\n";
                        $fails++;
                    } elsif ($word eq "after" && cmpv($ver, $ENV{VERSION}) >= 0) {
                        print "$where: \"after $ver\" is not older than the Cargo.toml version $ENV{VERSION}; write \"in $ENV{VERSION}\"\n";
                        $fails++;
                    }
                }
            }
        }
        close ARGV if eof;
        END {
            if ($fails) {
                print "\n$fails provenance line(s) name a release that has not shipped.\n";
                print "Name the release the item ships in: \"Added by B<n> in $ENV{VERSION}\".\n";
                exit 1;
            }
        }
    ' || exit 1

echo "provenance-check: every provenance line names a shipped or next release ($version)"
