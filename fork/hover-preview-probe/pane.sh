#!/bin/sh
# The probe pane's program: twelve rows of the same cited path, so any point
# in that block is on it, then nothing.
i=0
while [ $i -lt 12 ]; do printf '%s\n' "$1"; i=$((i+1)); done
exec sleep 600
