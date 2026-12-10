#!/usr/bin/env perl
# Part of design/check-literals.sh. Prints <file> as "file:line:text" lines with its comments blanked
# (newlines kept, so line numbers hold). One pass reads strings and comments together, so a "/*" or
# "//" inside a string is text, not a comment:
#   .css: /* */ comments; "..." and '...' strings are kept.
#   .rs:  /* */ and // comments; "...", r"..." and r#"..."# strings are kept.
use strict;
use warnings;

my $file = shift // die "usage: strip-comments.pl <file>\n";
my $rs = $file =~ /\.rs$/;
open my $fh, '<', $file or die "strip-comments.pl: cannot read $file: $!\n";
my $text = do { local $/; <$fh> };
close $fh;

sub blank { (my $x = $_[0]) =~ tr/\n//cd; $x }   # only the newlines stay

my $string = $rs
  ? qr/r(\#*)".*?"\1|"(?:[^"\\]|\\.)*"|'(?:[^'\\\n]|\\.)'/s
  : qr/"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'/;
my $comment = $rs ? qr{/\*.*?\*/|//[^\n]*}s : qr{/\*.*?\*/}s;

my $out = '';
while (1) {
  if ($text =~ /\G($string)/gc) { $out .= $1; next }
  if ($text =~ /\G($comment)/gc) { $out .= blank($1); next }
  if ($text =~ /\G(.)/gcs) { $out .= $1; next }
  last;
}
my $n = 0;
print map { $n++; "$file:$n:$_\n" } split /\n/, $out, -1;
