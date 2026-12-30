#!/bin/bash
# view.sh <out>: the overlay's program. Redraws a counter once a second, logs
# each tick and each key it reads, and exits on q.
out=$1 n=0
stty -icanon -echo
while :; do
  n=$((n+1))
  printf '\033[2J\033[HVIEW pid %s tick %s size %s\n' $$ $n "$(stty size)"
  echo "pid=$$ tick=$n t=$(date +%s)" >> "$out/view.log"
  if IFS= read -rsn1 -t 1 k; then
    echo "pid=$$ key=$k t=$(date +%s)" >> "$out/view.log"
    [ "$k" = q ] && { echo "pid=$$ exit t=$(date +%s)" >> "$out/view.log"; exit 0; }
  fi
done
