#!/bin/sh
# Starts a child that waits, writes the child's pid to $1, and waits for it.
sleep 60 &
echo $! > "$1.tmp" && mv "$1.tmp" "$1"
wait
