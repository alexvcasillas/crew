#!/bin/sh
# Ignores SIGINT and SIGTERM so only SIGKILL stops it.
trap '' INT TERM
echo $$ > "$1"
sleep 60
