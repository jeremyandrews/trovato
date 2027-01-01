#!/usr/bin/env perl
# Extract every interface string in the tree into a gettext template (.pot).
#
#   scripts/extract-pot.pl > translations/trovato.pot
#
# Reads the sources a translator's strings come from:
#   - templates (templates/**, plugins/*/templates/**): every t(s="...")
#     call, with its plural= and ctx= arguments when it has them;
#   - Rust (crates/kernel/src/**, plugins/*/src/**): UiMessage::new("..."),
#     .plural("...", n), and the words a form builder or handler writes
#     (.title("..."), .description("..."), .placeholder("..."),
#     FormElement::submit("..."), ui_html(.., "..."), text.html("..."), text.plain("..."),
#     i18n::text("..."), i18n::html("...")), a plugin's themed page title
#     (ApiResponse::themed("...")), the words of a form a plugin describes in
#     JSON ("title": "...", a submit's "value") or keeps in its `mod s`
#     (const X: &str = "..."), and the messages the error
#     page shows (error_response(.., "..."), const ..._MESSAGE, the headings).
#
# A string whose source is a variable (t(s=element.title)) is found where the
# variable is set, in Rust. The output is sorted, one entry per
# (context, source), each with the files it was found in.
use strict;
use warnings;
use File::Find;

my $root = shift @ARGV // '.';
chdir $root or die "cannot enter $root: $!\n";

my %entries;    # "ctx\x04msgid" => { id, plural, ctx, refs => {file:line => 1} }

sub unescape_dq {
    my ($s) = @_;
    # A Rust string continued on the next line: the backslash, the newline
    # and the next line's leading spaces are not part of it.
    $s =~ s/\\\n\s*//g;
    $s =~ s/\\(["\\nt])/$1 eq 'n' ? "\n" : $1 eq 't' ? "\t" : $1/ge;
    return $s;
}

sub add {
    my ($id, $plural, $ctx, $ref) = @_;
    return if !defined $id || $id eq '' || $id !~ /\p{L}/;
    $ctx //= '';
    my $key = "$ctx\x04$id";
    my $e = $entries{$key} //= { id => $id, ctx => $ctx, refs => {} };
    $e->{plural} //= $plural if defined $plural;
    $e->{refs}{$ref} = 1;
}

my $str = qr/"((?:[^"\\]|\\[\s\S])*)"|'([^']*)'/;

sub line_of {
    my ($text, $pos) = @_;
    return 1 + (substr($text, 0, $pos) =~ tr/\n//);
}

sub scan_template {
    my ($file, $text) = @_;
    # t( ... ) with literal s=; arguments may span lines.
    while ($text =~ /\bt\(\s*((?:[^()"']|"(?:[^"\\]|\\.)*"|'[^']*'|\([^()]*\))*)\)/g) {
        my ($args, $pos) = ($1, $-[0]);
        my %a;
        while ($args =~ /\b(s|plural|ctx)\s*=\s*(?:$str)/g) {
            $a{$1} = defined $2 ? unescape_dq($2) : $3;
        }
        next unless defined $a{s};
        add($a{s}, $a{plural}, $a{ctx}, "$file:" . line_of($text, $pos));
    }
}

sub scan_rust {
    my ($file, $text) = @_;
    # A backslash escapes any character, a newline too: a Rust string
    # continued on the next line.
    my $rs = qr/"((?:[^"\\]|\\[\s\S])*)"/;
    my @patterns = (
        qr/UiMessage::new\(\s*$rs/,
        qr/\.(?:title|description|placeholder)\(\s*$rs/,
        qr/FormElement::submit\(\s*$rs/,
        qr/\bui_html\(\s*[^,]+,\s*[^,]+,\s*$rs/,
        qr/\btext\.(?:html|plain)\(\s*$rs/,
        qr/\bi18n::Message::new\(\s*$rs/,
        qr/\bi18n::(?:text|html)\(\s*$rs/,
        # A plugin's themed page title, which the kernel translates.
        qr/\bApiResponse::themed\(\s*$rs/,
        qr/\bApiResponse::themed_with_status\(\s*[^,()]+,\s*$rs/,
        # A message a refusal shows on the error page.
        qr/\berror_response\(\s*StatusCode::\w+\s*,\s*$rs/,
        qr/\bconst [A-Z_]*MESSAGE: &str =\s*$rs/,
    );
    # The words of a form a plugin describes in JSON (`ApiResponse::form`),
    # which the kernel renders through `t`: its titles, descriptions,
    # placeholders and submit buttons.
    if ($file =~ m{^plugins/trovato_}) {
        push @patterns,
          qr/"(?:title|description|placeholder)"\s*:\s*$rs/,
          qr/"type"\s*:\s*"submit"\s*,\s*"value"\s*:\s*$rs/;
        # A plugin's sentences kept in its `mod s` (`.title(s::GROUPS)`, a
        # validation message), where a constant names each.
        while ($text =~ /^(\s*(?:pub(?:\([^)]*\))?\s+)?mod s\s*\{.*?^\s*\})/msg) {
            my ($block, $at) = ($1, $-[1]);
            while ($block =~ /\bconst\s+\w+\s*:\s*&(?:'static\s+)?str\s*=\s*$rs/g) {
                add(unescape_dq($1), undef, undef, "$file:" . line_of($text, $at + $-[0]));
            }
        }
    }
    # The error page's headings, by status.
    if ($file eq 'crates/kernel/src/middleware/error_page.rs') {
        push @patterns, qr/^\s*(?:\d{3}|s if s >= \d+) => $rs/m;
    }
    for my $re (@patterns) {
        while ($text =~ /$re/g) {
            add(unescape_dq($1), undef, undef, "$file:" . line_of($text, $-[0]));
        }
    }
    # A plural: UiMessage::new("one").plural("many", n)
    while ($text =~ /UiMessage::new\(\s*$rs\s*\)((?:\s*\.arg\([^()]*(?:\([^()]*\))?[^()]*\))*)\s*\.plural\(\s*$rs/g) {
        my ($one, $many) = (unescape_dq($1), unescape_dq($3));
        add($one, $many, undef, "$file:" . line_of($text, $-[0]));
    }
}

my @files;
find(
    {
        no_chdir => 1,
        wanted   => sub {
            my $f = $File::Find::name;
            $f =~ s{^\./}{};
            return if $f =~ m{(^|/)(target|node_modules|\.git)/};
            return if $f =~ m{/tests?/} && $f =~ /\.rs$/;
            push @files, $f
              if ($f =~ m{^(templates|plugins/[^/]+/templates)/.*\.html$})
              || ($f =~ m{^(crates/kernel/src|plugins/[^/]+/src)/.*\.rs$});
        },
    },
    '.'
);

for my $file (sort @files) {
    open my $fh, '<:encoding(UTF-8)', $file or die "$file: $!\n";
    local $/;
    my $text = <$fh>;
    close $fh;
    if ($file =~ /\.html$/) { scan_template($file, $text) }
    else {
        # Not test modules: their strings are fixtures.
        $text =~ s/#\[cfg\(test\)\].*//s;
        scan_rust($file, $text);
    }
}

binmode STDOUT, ':encoding(UTF-8)';

sub po_str {
    my ($s) = @_;
    $s =~ s/\\/\\\\/g;
    $s =~ s/"/\\"/g;
    $s =~ s/\n/\\n/g;
    $s =~ s/\t/\\t/g;
    return "\"$s\"";
}

print <<'HEADER';
# Trovato interface strings: the gettext template every translation starts
# from. Generated by scripts/extract-pot.pl; do not edit by hand. Translate a
# copy into <lang>.po and load it with
#   trovato locale import --language <lang> <lang>.po
msgid ""
msgstr ""
"Content-Type: text/plain; charset=UTF-8\n"

HEADER

for my $key (sort keys %entries) {
    my $e = $entries{$key};
    my @refs = map { $_->[0] }
      sort { $a->[1] cmp $b->[1] || $a->[2] <=> $b->[2] }
      map { [ $_, /^(.*):(\d+)$/ ] } keys %{ $e->{refs} };
    @refs = (@refs[0 .. 4], '...') if @refs > 6;
    print "#: $_\n" for @refs;
    print "msgctxt " . po_str($e->{ctx}) . "\n" if $e->{ctx} ne '';
    print "msgid " . po_str($e->{id}) . "\n";
    if (defined $e->{plural}) {
        print "msgid_plural " . po_str($e->{plural}) . "\n";
        print "msgstr[0] \"\"\nmsgstr[1] \"\"\n\n";
    }
    else {
        print "msgstr \"\"\n\n";
    }
}
