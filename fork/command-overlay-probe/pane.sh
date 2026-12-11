#!/bin/sh
# pane.sh <out>: a tab's program. Logs its pane id and size at start and on
# every SIGWINCH, and redraws a counter once a second.
out=$1 name=p${WEZTERM_PANE:-?} n=0
log() { echo "$name $1 $(stty size) t=$(date +%s)" >> "$out/winch.log"; }
trap 'log winch' WINCH
log start
while :; do n=$((n+1)); printf '\rPANE %s tick %s' "$name" $n; sleep 1; done
