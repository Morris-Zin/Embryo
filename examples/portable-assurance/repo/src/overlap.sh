#!/bin/sh
set -eu

if [ "$1" -lt "$4" ] && [ "$3" -lt "$2" ]; then
    printf '%s\n' overlap
else
    printf '%s\n' separate
fi
