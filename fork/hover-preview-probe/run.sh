#!/bin/sh
# run.sh <dir> <helper> <owner> <out-dir>
#
# Drives hover_preview with posted input, as a person would: hold Option over
# a path, move off it, reach into the preview, scroll, press, release, keep
# with Return, come back to the kept window, drag an edge. <dir> holds
# wezterm-gui and the compiled driver; <helper> is the preview program, which
# must speak the protocol in docs/config/lua/config/hover_preview.md and take
# `--peek`; <owner> is the name the system gives the helper's windows. Each
# check prints PASS or FAIL and the exit code is the number failed. Run it in
# the checks VM, from inside ~/Development:
#
#   b=target/hover-probe/run-$(date +%s); mkdir -p $b
#   cp -c target/release/wezterm-gui target/release/wezterm $b/
#   swiftc -O fork/hover-preview-probe/drive.swift -o $b/drive
#   cp -cR <helper>.app $b/
#   checks-vm run --timeout 300 -- fork/hover-preview-probe/run.sh \
#     $PWD/$b $PWD/$b/<helper>.app/Contents/MacOS/<helper> <owner> $PWD/$b/out
#
# Copy the binaries to a new folder for each run, as the other probes do. The
# helper is started once on its own first: a program at a new path took 3 to
# 9 s to start the first time in the guest (macOS 26.6.2, 2026-12-15), longer
# than a held preview should have to wait.
#
# The terminal's debug log goes to <out-dir>/gui.log, with every window event.
# Between the driver's `MARK inside-begin` and `MARK inside-end` lines the
# pointer is over the helper's window; the MouseEvent lines in that span are
# the motion the terminal still receives there.
set -u
[ $# -eq 4 ] || { echo "usage: run.sh <dir> <helper> <owner> <out-dir>"; exit 2; }
bin=$1 helper=$2 owner=$3 out=$4
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
unset WEZTERM_UNIX_SOCKET WEZTERM_PANE WEZTERM_CONFIG_FILE
i=1; : > "$out/long.swift"
while [ $i -le 400 ]; do echo "let line$i = $i // xxxxxxxxxxxxxxxxxxxxxxxx" >> "$out/long.swift"; i=$((i+1)); done
export PROBE_HERE=$here PROBE_FILE="$out/long.swift:200" PROBE_HELPER=$helper

( printf '{"text":"%s","cwd":"/tmp","anchor":{"x":900,"y":600,"left":800,"top":590,"width":300,"height":20}}\n' "$PROBE_FILE"; sleep 45 ) 2>/dev/null |
  "$helper" --peek > "$out/warm.out" 2> "$out/warm.err" &
wpid=$!
n=0
while [ $n -lt 140 ] && ! grep -q ready "$out/warm.out" 2>/dev/null && kill -0 $wpid 2>/dev/null; do sleep 0.25; n=$((n+1)); done
grep -q ready "$out/warm.out" || { echo "the helper did not report ready on its own within $((n / 4)) s"; head -c 600 "$out/warm.err"; kill $wpid 2>/dev/null; exit 1; }
kill $wpid 2>/dev/null

WEZTERM_LOG=wezterm_gui::termwindow=debug,info "$bin/wezterm-gui" --config-file "$here/probe.lua" start --always-new-process --class probe > "$out/gui.log" 2>&1 &
pid=$!
t0=$(date +%s); win=
while [ $(( $(date +%s) - t0 )) -lt 60 ]; do
  kill -0 $pid 2>/dev/null || { echo "the GUI exited early"; tail -5 "$out/gui.log"; exit 1; }
  win=$(osascript -l JavaScript "$here/../vm-gui/window-id.js" $pid 2>/dev/null)
  [ -n "$win" ] && break
  sleep 0.25
done
[ -n "$win" ] || { echo "no window after 60 s"; kill $pid; exit 1; }
sleep 3
"$bin/drive" $pid "$owner" "$out" > "$out/drive.log" 2>&1; rc=$?
cat "$out/drive.log"
kill $pid 2>/dev/null; wait $pid 2>/dev/null
exit $rc
