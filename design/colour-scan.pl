#!/usr/bin/env perl
# Part of design/check-literals.sh. Reads "file:line:text" lines (comments already blanked) on stdin and
# prints the lines that hold a colour literal where a colour can be:
#   css: declaration values only. Selectors and @rules (#id, .a:hover) are blanked, and so are quoted
#        strings, except a url("data:...") string, whose inline SVG can hold colours (%23hex included).
#   rs:  string literals only (the SVG art.rs draws), raw strings r#"..."# included. Rust code, names
#        such as fn color(), and char literals are blanked.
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

# every CSS named colour, and transparent
my $names = join '|', sort { length $b <=> length $a } qw(
  transparent aliceblue antiquewhite aqua aquamarine azure beige bisque black blanchedalmond blue
  blueviolet brown burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk crimson cyan
  darkblue darkcyan darkgoldenrod darkgray darkgreen darkgrey darkkhaki darkmagenta darkolivegreen
  darkorange darkorchid darkred darksalmon darkseagreen darkslateblue darkslategray darkslategrey
  darkturquoise darkviolet deeppink deepskyblue dimgray dimgrey dodgerblue firebrick floralwhite
  forestgreen fuchsia gainsboro ghostwhite gold goldenrod gray green greenyellow grey honeydew hotpink
  indianred indigo ivory khaki lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral
  lightcyan lightgoldenrodyellow lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen
  lightskyblue lightslategray lightslategrey lightsteelblue lightyellow lime limegreen linen magenta
  maroon mediumaquamarine mediumblue mediumorchid mediumpurple mediumseagreen mediumslateblue
  mediumspringgreen mediumturquoise mediumvioletred midnightblue mintcream mistyrose moccasin
  navajowhite navy oldlace olive olivedrab orange orangered orchid palegoldenrod palegreen
  paleturquoise palevioletred papayawhip peachpuff peru pink plum powderblue purple rebeccapurple red
  rosybrown royalblue saddlebrown salmon sandybrown seagreen seashell sienna silver skyblue slateblue
  slategray slategrey snow springgreen steelblue tan teal thistle tomato turquoise violet wheat white
  whitesmoke yellow yellowgreen
);
my $lower = qr/(?:$names)/;   # a whole Rust string is a colour only as CSS writes one, in lower case
$names = qr/(?:$names)/i;

if ($mode eq 'css') {
  # a data: URL string is scanned (its SVG can hold colours); every other quoted string is blanked
  $text =~ s{(url\(\s*)?("(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*')}{
    my ($u, $s) = ($1 // '', $2);
    $u ne '' && $s =~ /^["']\s*data:/i ? "$u$s" : $u . blank($s)
  }ge;
  $text =~ s{(^|[{};])([^{};]*)(?=\{)}{ $1 . blank($2) }ge;
} elsif ($mode eq 'rs') {
  # keep string literals ("...", r"...", r#"..."#, b"..."), blank code and char literals
  my $out = '';
  while (1) {
    if ($text =~ /\G(b?r(\#*)".*?"\2|b?"(?:[^"\\]|\\.)*")/gcs) { $out .= $1; next }
    if ($text =~ /\G(b?'(?:[^'\\\n]|\\.|\\u\{[0-9a-fA-F]+\})')/gc) { $out .= blank($1); next }
    if ($text =~ /\G([A-Za-z_][A-Za-z0-9_]*|.)/gcs) { $out .= blank($1); next }
    last;
  }
  $text = $out;
} else {
  die "colour-scan.pl: unknown mode $mode\n";
}
$text =~ s{var\(--[A-Za-z0-9_-]+}{ blank($&) }ge;
$text =~ s{url\(\s*(?:\\?["'])?#[^)]*\)}{ blank($&) }ge;

my $h   = qr/(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})(?![\w-])/;
my $hex = qr/(?<![\w#-])(?:#|%23)$h/;
my $fn  = qr/(?<![\w-])(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color-mix|color)\(/i;
my $attr = qr/(?:fill|stroke|color|stop-color|flood-color|lighting-color|background(?:-color)?)/i;
# a colour built at run time: fill="#{...}" in a format string
my $built = qr/(?<![\w-])$attr\s*(?:=\s*\\?["']|:\s*)#\{/;
# In CSS a named colour anywhere in a value is one. In art.rs strings, words are also text ("CRIMSON" is a
# loud word), so there it counts as an attribute or style value (fill="white", fill=\"white\", fill:white)
# or as a whole lower-case string ("white"; "CRIMSON" is a loud word).
my $nm = $mode eq 'css'
  ? qr/(?<![\w-])$names(?![\w-])/
  : qr/(?:=\\?["']|:\s*)$names(?![\w-])|(?<![\w\\])"$lower"/;

my @t = split /\n/, $text, -1;
for my $i (0 .. $#lines) {
  my $l = $t[$i] // '';
  print "$lines[$i]\n" if $l =~ $hex || $l =~ $fn || $l =~ $nm || $l =~ $built;
}
