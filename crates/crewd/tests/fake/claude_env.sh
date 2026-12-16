#!/bin/sh
# Writes the build-parallelism variables it sees to $1.
env | grep -E '^(CARGO_BUILD_JOBS|MAKEFLAGS|CMAKE_BUILD_PARALLEL_LEVEL|GOFLAGS)=' | sort > "$1.tmp"
mv "$1.tmp" "$1"
