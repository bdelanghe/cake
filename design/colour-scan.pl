#!/usr/bin/env perl
# Part of design/check-literals.sh. Reads "file:line:text" lines (comments already blanked) on stdin and
# prints the lines that hold a colour literal where a colour can be:
#   css: declaration values only. Selectors and @rules (#id, .a:hover) and quoted strings are blanked.
#   rs:  string literals only (the SVG art.rs draws). Rust names such as fn color() are blanked.
# Then var(--token) names and url(#id) references are blanked, so --m-teal and url(#fade) are not colours.
# Blanking keeps every newline, so each hit is reported on its own line number.
use strict;
use warnings;

my $mode = shift // die "usage: colour-scan.pl css|rs\n";
my (@lines, $text);
while (my $l = <STDIN>) {
  chomp $l;
  $l =~ /^[^:]+:[0-9]+:(.*)$/s or next;
  push @lines, $l;
  $text .= "$1\n";
}
exit 0 unless @lines;

sub blank { (my $x = $_[0]) =~ tr/\n/ /c; $x }

if ($mode eq 'css') {
  $text =~ s{"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'}{ blank($&) }ge;
  $text =~ s{(^|[{};])([^{};]*)(?=\{)}{ $1 . blank($2) }ge;
} elsif ($mode eq 'rs') {
  my $out = '';
  while ($text =~ /\G(?:("(?:[^"\\]|\\.)*")|([^"]+|"))/gcs) { $out .= defined $1 ? $1 : blank($2) }
  $text = $out;
} else {
  die "colour-scan.pl: unknown mode $mode\n";
}
$text =~ s{var\(--[A-Za-z0-9_-]+}{ blank($&) }ge;
$text =~ s{url\(\s*#[^)]*\)}{ blank($&) }ge;

my $hex = qr/(?<![\w#-])#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})(?![\w-])/;
my $fn  = qr/(?<![\w-])(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color-mix|color)\(/i;
my $names = qr/(?:white|black|red|green|blue|yellow|orange|pink|purple|gray|grey|silver|gold|navy|teal|maroon|magenta|cyan|lime|fuchsia|aqua|olive|brown|violet|indigo|crimson|coral|salmon|tomato|hotpink|deeppink)/i;
# In CSS a named colour anywhere in a value is one. In art.rs strings, words are also text ("CRIMSON" is a
# loud word), so there it counts only as an attribute or style value: fill="white", fill=\"white\", fill:white.
my $nm = $mode eq 'css'
  ? qr/(?<![\w-])$names(?![\w-])/
  : qr/(?:=\\?["']|:\s*)$names(?![\w-])/;

my @t = split /\n/, $text, -1;
for my $i (0 .. $#lines) {
  my $l = $t[$i] // '';
  print "$lines[$i]\n" if $l =~ $hex || $l =~ $fn || $l =~ $nm;
}
