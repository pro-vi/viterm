#!/bin/sh
# run.sh <wezterm-gui> <out-dir> [runs]
# Runs the probe window in both forms, `report` and `follow`, [runs] times each
# (default 2), ends each window by the pid it started, and has check.py judge
# all of them. Exits 0 on a pass; README.md says what that is.
set -u
[ $# -ge 2 ] || { echo "usage: run.sh <wezterm-gui> <out-dir> [runs]"; exit 2; }
[ "${CHECKS_VM:-}" = 1 ] || { echo "run this in the checks VM: checks-vm run -- $0 ..."; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
gui=$1 runs=${3:-2}
mkdir -p "$2" && out=$(cd "$2" && pwd) || exit 2
unset WEZTERM_UNIX_SOCKET WEZTERM_PANE WEZTERM_CONFIG_FILE
# WezTerm watches the config's folder, so nothing is written there.
one() {
  file=$out/$1-$2.jsonl log=$out/$1-$2.log
  rm -f "$file"
  PROBE_OUT=$file PROBE_FOLLOW=$([ "$2" = follow ] && echo 1 || echo 0) \
    "$gui" --config-file "$here/probe.lua" start --always-new-process --class fitprobe > "$log" 2>&1 &
  pid=$!
  waited=0
  while [ $waited -lt 1200 ] && kill -0 $pid 2>/dev/null && ! grep -q '"kind":"done"' "$file" 2>/dev/null; do
    sleep 1; waited=$((waited + 1))
  done
  kill $pid 2>/dev/null; wait $pid 2>/dev/null
  rm -f "$HOME/.local/share/wezterm/gui-sock-$pid"
  grep -q '"kind":"done"' "$file" 2>/dev/null && return 0
  echo "the $1-$2 window did not finish; the end of $log:"; tail -5 "$log"; return 1
}
files=
n=1
while [ $n -le "$runs" ]; do
  for form in report follow; do
    one $n $form || exit 3
    files="$files $out/$n-$form.jsonl"
  done
  n=$((n + 1))
done
cd "$out" && python3 "$here/check.py" $(for f in $files; do basename "$f"; done)
