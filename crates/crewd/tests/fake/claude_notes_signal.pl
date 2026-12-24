#!/usr/bin/perl
# Notes its pid once it listens for signals, then the signal that ends it.
# Not a shell script: a shell can't trap a SIGINT that was ignored when it started.
sub note { open my $f, '>>', $ARGV[0] or die; print $f "$_[0]\n"; }
$SIG{$_} = sub { note($_[0]); exit 1 } for qw(INT TERM);
note($$);
sleep 60;
