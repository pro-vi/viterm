#!/bin/sh
# shot.sh <wezterm-gui> <config.lua> <out.png> [settle-seconds]
#
# Opens a throwaway GUI with that config, waits until its window is on screen,
# prints `wezterm cli list` from the GUI's own socket when a `wezterm` binary
# sits beside the GUI, pictures the window into <out.png>, and ends the GUI by
# the pid it started. Run it in the checks VM, from inside ~/Development:
#
#   checks-vm run --timeout 180 -- fork/vm-gui/shot.sh \
#     $PWD/target/debug/wezterm-gui $PWD/target/probe.lua $PWD/target/probe.png
#
# There the config must set front_end = "WebGpu" (OpenGL and Software fail to
# create a window), and every path must be inside ~/Development, the only
# folder the VM shares. settle-seconds (default 2) is the wait between the
# window appearing and the picture, for its first frames to be drawn.
set -u
[ $# -ge 3 ] || { echo "usage: shot.sh <wezterm-gui> <config.lua> <out.png> [settle-seconds]"; exit 2; }
gui=$1 cfg=$2 out=$3 settle=${4:-2}
here=$(cd "$(dirname "$0")" && pwd)
log=${out%.png}.log
unset WEZTERM_UNIX_SOCKET WEZTERM_PANE WEZTERM_CONFIG_FILE
t0=$(date +%s)
"$gui" --config-file "$cfg" start --always-new-process --class probe > "$log" 2>&1 &
pid=$!
sock=$HOME/.local/share/wezterm/gui-sock-$pid
finish() { kill $pid 2>/dev/null; wait $pid 2>/dev/null; rm -f "$sock"; }
win=
while [ $(( $(date +%s) - t0 )) -lt 60 ]; do
  if ! kill -0 $pid 2>/dev/null; then
    echo "the GUI exited before it showed a window; the end of $log:"; tail -5 "$log"; exit 1
  fi
  win=$(osascript -l JavaScript "$here/window-id.js" $pid 2>/dev/null)
  [ -n "$win" ] && break
  sleep 0.25
done
if [ -z "$win" ]; then echo "no window after 60 s; the end of $log:"; tail -5 "$log"; finish; exit 1; fi
echo "window $win on screen $(( $(date +%s) - t0 )) s after start"
sleep "$settle"
cli=$(dirname "$gui")/wezterm
# --no-auto-start: a socket that does not answer must not start a mux server.
[ -x "$cli" ] && WEZTERM_UNIX_SOCKET=$sock "$cli" cli --no-auto-start list
screencapture -x -o -l"$win" "$out"; shot=$?
finish
[ $shot -eq 0 ] && echo "picture: $out"
exit $shot
