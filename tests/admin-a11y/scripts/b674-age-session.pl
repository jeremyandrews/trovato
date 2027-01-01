#!/usr/bin/env perl
# Make the sign in of session <id> (Redis database <db>) <ago> seconds old:
# patch the msgpack uint32 after the `signed_in_at` key in place, keep the TTL.
use strict; use warnings; use IO::Socket::INET;
my ($id, $db, $ago) = @ARGV;
my $s = IO::Socket::INET->new(PeerAddr => '127.0.0.1', PeerPort => 6379) or die "redis: $!";
binmode $s;
sub cmd { my @a = @_; my $out = "*" . scalar(@a) . "\r\n"; $out .= '$' . length($_) . "\r\n$_\r\n" for @a; print $s $out; }
sub line { my $l = <$s>; $l =~ s/\r\n$//; $l }
sub reply { my $l = line(); my $t = substr($l, 0, 1);
  if ($t eq '$') { my $n = substr($l, 1); return undef if $n < 0; my $buf = ''; read($s, $buf, $n + 2); return substr($buf, 0, $n); }
  return $l; }
cmd('SELECT', $db); reply();
cmd('GET', $id); my $v = reply(); defined $v or die "no session $id";
my $key = "\xacsigned_in_at\xce";
my $at = index($v, $key); $at >= 0 or die "no signed_in_at in session";
substr($v, $at + length($key), 4) = pack('N', time() - $ago);
cmd('SET', $id, $v, 'KEEPTTL'); my $r = reply(); print "$r\n";
