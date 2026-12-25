#!/usr/bin/env perl
#
# Deletes the fields that only describe a crate from Cargo.toml files, in place:
#
#   perl scripts/docker-recipe-manifests.pl <Cargo.toml>...
#
# The Dockerfile's planner stage runs it before `cargo chef prepare`, whose
# recipe keys the image's dependency layer: a reworded description is no reason
# to compile every dependency again (B575az). Only the fields below, only in
# [package] and [workspace.package], however TOML lets them be written: indented,
# in any quotes, over several lines, as a dotted key or as a table of their own.
# Every other byte stays as it is. A line it cannot read is an error, not a
# guess. scripts/ci-check-docker-recipe.sh tests it with the planner stage.
#
# Perl because the image has it; it uses no module that is not part of it.
use strict;
use warnings;

my $fields = qr/description|keywords|categories|homepage|documentation|readme|authors|repository|license|license-file/;

my $ws      = qr/[ \t]*+/;
my $end     = qr/$ws(?:#[^\n]*+)?(?:\n|\z)/;
my $string  = qr/"""(?:\\.|(?!""").)*+"{3,5}+|'''(?:(?!''').)*+'{3,5}+|"(?:[^"\\\n]|\\.)*+"|'[^'\n]*+'/s;
my $name    = qr/[A-Za-z0-9_-]++|"[^"\n]*+"|'[^'\n]*+'/;
my $key     = qr/$name(?:$ws\.$ws$name)*+/;
# An array or an inline table, whatever it holds.
my $nested  = qr/(?<nested>[\[{](?:[^\[\]{}"'#]++|$string|#[^\n]*+|(?&nested))*+[\]}])/;
my $value   = qr/$string|$nested|[^\s"'\[\]{}#][^\n#]*+/;

# A key's path without its quotes and spaces.
sub path { join '.', map { s/^["']|["']$//gr } $_[0] =~ /$name/g }

for my $file (@ARGV) {
    open my $in, '<:raw', $file or die "$file: $!\n";
    my $text = do { local $/; <$in> } // '';
    close $in;
    my ($out, $table) = ('', '');
    pos($text) = 0;
    while (pos($text) < length $text) {
        my $start = pos $text;
        my $path;
        if ($text =~ /\G$ws\[\[?$ws($key)$ws\]\]?$end/gc) {
            $path = $table = path($1);
        } elsif ($text =~ /\G$ws($key)$ws=$ws$value$end/gc) {
            $path = ($table eq '' ? '' : "$table.") . path($1);
        } elsif ($text =~ /\G$end/gc) {
            $path = '';
        } else {
            my $line = 1 + (substr($text, 0, $start) =~ tr/\n//);
            die "$file:$line: a line docker-recipe-manifests.pl cannot read\n";
        }
        next if $path =~ /^(?:workspace\.)?package\.(?:$fields)(?:\.|$)/;
        $out .= substr $text, $start, pos($text) - $start;
    }
    next if $out eq $text;
    open my $to, '>:raw', $file or die "$file: $!\n";
    print $to $out;
    close $to or die "$file: $!\n";
}
