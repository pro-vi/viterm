#!/bin/sh
# run.sh <wezterm-gui> <out-dir>
#
# Proves ToggleCommandOverlay in a GUI attached to a mux server of its own, as
# a GUI attached to a long-running mux server is used. The server and the GUI
# are the binaries beside <wezterm-gui>; the steps are in probe.lua: two tabs,
# the overlay shown, a key sent to it, hidden, shown, the window resized,
# another tab activated and the first again, shown again, then q; then shown
# again, the covered tab activated, shown, and CloseCurrentPane. The pane
# sizes are read 3 s after each step and a picture taken 5 s after it, into
# <out-dir>, then each check prints PASS or
# FAIL. Run it in the checks VM, from inside ~/Development:
#
#   b=target/vm-bin-$(date +%s); mkdir -p $b
#   cp -c target/debug/wezterm-gui target/debug/wezterm target/debug/wezterm-mux-server $b/
#   checks-vm run --timeout 240 -- fork/command-overlay-probe/run.sh $PWD/$b/wezterm-gui $PWD/target/overlay-probe
#
# Copy the binaries to a new folder for each run: the VM's shared folder can
# serve an earlier copy of a file that cargo replaced, or report a replaced
# file as missing (checks-vm as of bootstrap 1c66bfbe, macOS 26.6.2 guest).
# <out-dir> must be inside ~/Development; the mux socket is made on the
# guest's own disk, since a Unix socket cannot be made in the shared folder.
set -u
[ $# -eq 2 ] || { echo "usage: run.sh <wezterm-gui> <out-dir>"; exit 2; }
gui=$1 out=$2
bin=$(dirname "$gui")
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
rm -f "$out"/step-*.png "$out/steps.log" "$out/winch.log" "$out/view.log" "$out/step.txt" "$out/gui.log" "$out/server.log" "$out/sizes.txt"
unset WEZTERM_UNIX_SOCKET WEZTERM_PANE WEZTERM_CONFIG_FILE
sockdir=$(mktemp -d /tmp/command-overlay-probe.XXXX)
export PROBE_HERE=$here PROBE_OUT=$out PROBE_SOCK=$sockdir/sock
"$bin/wezterm-mux-server" --config-file "$here/probe.lua" > "$out/server.log" 2>&1 &
spid=$!
i=0
while [ ! -S "$PROBE_SOCK" ] && [ $i -lt 150 ]; do sleep 0.1; i=$((i+1)); done
[ -S "$PROBE_SOCK" ] || { echo "no mux socket"; tail -5 "$out/server.log"; kill $spid; exit 1; }
t0=$(date +%s)
"$gui" --config-file "$here/probe.lua" connect probe > "$out/gui.log" 2>&1 &
pid=$!
finish() { kill $pid 2>/dev/null; wait $pid 2>/dev/null; kill $spid 2>/dev/null; wait $spid 2>/dev/null; rm -rf "$sockdir"; }
win=
while [ $(( $(date +%s) - t0 )) -lt 60 ]; do
  kill -0 $pid 2>/dev/null || { echo "the GUI exited early"; tail -5 "$out/gui.log"; finish; exit 1; }
  win=$(osascript -l JavaScript "$here/../vm-gui/window-id.js" $pid 2>/dev/null)
  [ -n "$win" ] && break
  sleep 0.25
done
[ -n "$win" ] || { echo "no window after 60 s"; finish; exit 1; }
last=
while [ $(( $(date +%s) - t0 )) -lt 150 ]; do
  step=$(cat "$out/step.txt" 2>/dev/null)
  if [ -n "$step" ] && [ "$step" != "$last" ]; then
    last=$step
    [ "$step" = end ] && break
    sleep 3
    echo "== $step" >> "$out/sizes.txt"
    WEZTERM_UNIX_SOCKET=$PROBE_SOCK "$bin/wezterm" cli --no-auto-start list --format json |
      python3 -c 'import json, sys
for p in json.load(sys.stdin): print("p%d %dx%d" % (p["pane_id"], p["size"]["rows"], p["size"]["cols"]))' >> "$out/sizes.txt"
    sleep 2
    screencapture -x -o -l"$win" "$out/step-$step.png"
  fi
  sleep 0.3
done
finish

state() { sed -n "s/.*probe: before $1 shown=\([a-z]*\) pane=\([0-9]*\) domain=\([a-z]*\) bar_active=\([0-9]*\).*/\1 \2 \3 \4/p" "$out/gui.log"; }
check() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: expected '$3', got '$2'"; fi; }
check "toggle shows it, in the local domain" "$(state key2 | cut -d' ' -f1,3)" "true local"
check "a key reaches the overlay's program" "$(grep -c 'key=2' "$out/view.log")" 1
check "toggle hides it" "$(state on2 | cut -d' ' -f1)" "false"
check "format-tab-title gets no tab as active while it is shown" "$(state key2 | cut -d' ' -f4)" 0
check "format-tab-title gets the active tab again once it is hidden" "$(state on2 | cut -d' ' -f4)" 1
check "toggle shows it again" "$(state resize | cut -d' ' -f1)" "true"
check "activating another tab hides it" "$(state back-tab1 | cut -d' ' -f1)" "false"
check "it stays hidden on returning to the tab" "$(state on3 | cut -d' ' -f1)" "false"
# The first program's lines: up to the q that ends it.
first=$(sed '/ exit /q' "$out/view.log")
check "one program throughout" "$(printf '%s\n' "$first" | sed -n 's/^pid=\([0-9]*\) .*/\1/p' | sort -u | wc -l | tr -d ' ')" 1
gaps=$(printf '%s\n' "$first" | sed -n 's/.* tick=[0-9]* t=\([0-9]*\)$/\1/p' | awk 'NR > 1 && $1 - p > 2 { n++ } { p = $1 } END { print n + 0 }')
check "it kept running while hidden (no gap over 2 s)" "$gaps" 0
check "q ends it and the overlay closes" "$(grep -c ' exit ' "$out/view.log") $(state on4 | cut -d' ' -f1)" "1 false"
check "activating the tab it covers hides it" "$(state self-tab | cut -d' ' -f1) $(state on5 | cut -d' ' -f1)" "true false"
check "CloseCurrentPane while it is shown closes it" "$(state close | cut -d' ' -f1) $(state end | cut -d' ' -f1)" "true false"
check "... and leaves the covered tab's pane" "$(sed -n '/^== close$/,/^== /p' "$out/sizes.txt" | grep -c '^p')" 2
before=$(sed -n '1,/^== resize$/p' "$out/sizes.txt" | grep '^p' | sort -u | wc -l | tr -d ' ')
check "the tabs' panes keep one size until the window is resized" "$before" 2
t_on=$(sed -n 's/^on t=//p' "$out/steps.log") t_resize=$(sed -n 's/^resize t=//p' "$out/steps.log")
winch=$(awk -v a="$t_on" -v b="$t_resize" '$2 == "winch" { t = substr($NF, 3); if (t >= a && t < b) n++ } END { print n + 0 }' "$out/winch.log")
check "no pane gets SIGWINCH from showing or hiding it" "$winch" 0
