#!/usr/bin/env perl
# Part of design/check-literals.sh. Reads one file from design/storybook/stories/screens/ and prints a
# "file:line: rule: text" line for each thing a screen may not hold. A screen is a composition: it places
# the system's components (the generated parts) and nothing of its own, so it has
#   import  no import from outside the system: only the generated parts (design/parts/), the tokens
#           (design/tokens.*), the Storybook's own chrome (.storybook/), the guide helper
#           (scripts/guide.mjs) and files beside it in screens/;
#   style   no inline style: no style="" attribute, <style> block, .style, cssText, setProperty or
#           constructed stylesheet (layout and looks come from the system's classes);
#   colour  no colour of its own: no colour function, no quoted hex colour, and no fill, stroke, color,
#           stop-color or background attribute holding anything but var(--token), currentColor, none,
#           inherit or url(#id);
#   size    no size of its own: no number with a CSS unit, and no width="" or height="" number;
#   font    no font of its own: no font-family, font-size, font shorthand or @font-face.
# Comments are blanked first (newlines kept, so line numbers hold); strings, templates and regular
# expressions are read as such, so a "//" inside one is text. A .json file beside a story is data: it is
# read as text under the same rules, except import and the quoted-hex rule (a "#291" is a pull request).
use strict;
use warnings;

my $file = shift // die "usage: screen-scan.pl <file>\n";
open my $fh, '<', $file or die "screen-scan.pl: cannot read $file: $!\n";
my $text = do { local $/; <$fh> };
close $fh;
my $json = $file =~ /\.json$/;

sub blank { (my $x = $_[0]) =~ tr/\n/ /c; $x }

unless ($json) {
  my ($out, $prev) = ('', '');
  while (1) {
    if ($text =~ /\G("(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|`(?:[^`\\]|\\.)*`)/gcs) { $out .= $1; $prev = '"'; next }
    if ($text =~ m{\G(/\*.*?\*/|//[^\n]*)}gcs) { $out .= blank($1); next }
    # a regular expression literal: a "/" where an operand can start
    if (($prev eq '' || $prev =~ /[(,=:\[!&|?{};]/) && $text =~ m{\G(/(?![*/])(?:[^/\\\n\[]|\\.|\[(?:[^\]\\\n]|\\.)*\])+/[a-z]*)}gc) { $out .= $1; $prev = '/'; next }
    if ($text =~ /\G(\s+)/gc) { $out .= $1; next }
    if ($text =~ /\G(.)/gcs) { $out .= $1; $prev = $1; next }
    last;
  }
  $text = $out;
}

my @hits;
sub hit { my ($pos, $rule, $what) = @_; my $line = 1 + (substr($text, 0, $pos) =~ tr/\n//); push @hits, [$line, $rule, $what]; }

unless ($json) {
  my $ok = qr{^(?:\./(?!.*\.\.)|\.\./\.\./\.\./parts/|\.\./\.\./\.\./tokens(?:\.css|\.json|-lib\.ts)$|\.\./\.\./\.storybook/|\.\./\.\./scripts/guide\.mjs$)};
  while ($text =~ /\b(?:import\s*(?:[\w\s{},*\$]*?\bfrom\s*)?|import\s*\(\s*|require\s*\(\s*|new\s+URL\s*\(\s*)(["'`])([^"'`\n]*)\1/g) {
    my ($spec, $pos) = ($2, $-[0]);
    (my $bare = $spec) =~ s/\?[\w=&-]*$//;
    hit($pos, 'import', "\"$spec\" is outside the system") unless $bare =~ $ok;
  }
}

my $h = qr/(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})/;
my @rules = (
  [ style  => qr/(?<![\w-])style\s*=|<style\b|\.style\b|\bcssText\b|\bsetProperty\s*\(|\binsertRule\s*\(|\badoptedStyleSheets\b|\bCSSStyleSheet\b/ ],
  [ colour => qr/(?<![\w-])(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color-mix)\(/i ],
  [ colour => qr/(?<![\w-])(?:fill|stroke|color|stop-color|flood-color|lighting-color|bgcolor|background(?:-color)?)\s*=\s*\\?["'`]\s*(?!var\(--|currentColor\b|none\b|inherit\b|url\(\s*#)/ ],
  [ size   => qr/(?<![\w.#-])(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:px|rem|em|pt|vw|vh|vmin|vmax|svh|dvh|lvh|ch|deg|turn|ms)\b/ ],
  [ size   => qr/(?<![\w-])(?:width|height)\s*=\s*\\?["'`]?\s*[0-9.]/ ],
  [ font   => qr/(?<![\w-])font(?:-(?:family|size|weight|style|variant))?\s*[:=]|\bfontFamily\b|\@font-face|\bFontFace\b/ ],
);
push @rules, [ colour => qr/(["'`])(?:#|%23)$h\1/ ] unless $json;
for my $r (@rules) {
  my ($rule, $re) = @$r;
  while ($text =~ /$re/g) {
    my $pos = $-[0];
    my $ls = rindex($text, "\n", $pos) + 1; my $le = index($text, "\n", $pos); $le = length $text if $le < 0;
    (my $l = substr($text, $ls, $le - $ls)) =~ s/^\s+|\s+$//g;
    hit($pos, $rule, length($l) > 110 ? substr($l, 0, 107) . '...' : $l);
  }
}
my %seen;
for my $x (sort { $a->[0] <=> $b->[0] || $a->[1] cmp $b->[1] } @hits) {
  my $k = "$x->[0]:$x->[1]"; next if $seen{$k}++;
  print "$file:$x->[0]: $x->[1]: $x->[2]\n";
}
